//! Monomorphization (lane 035, S1; R-TRT-1, R-TRT-5).
//!
//! An AST-to-AST pass that runs after the checks and before `lower_is`, so the interpreter, the MIR and the C emitter
//! see only plain functions. The checker resolves each `recv.m(args)` of a user trait to the impl method `Trait::m[Type]`
//! (`TraitSite`), and each call of a generic function to its type arguments (`InstSite`). Here:
//!
//! - a resolved method call becomes a plain call of the impl function;
//! - each generic function is cloned once per distinct list of type arguments, under the name `f[A,B]`, with its
//!   parameter types, return type, `let` annotations and bodies substituted; a bound method of a type parameter
//!   (`Ord::le[T]`) becomes `Ord::le[A]` in the instance;
//! - each call of a generic function becomes a call of its instance;
//! - the generic functions themselves are dropped from the program: only instances and non-generic functions remain.

use crate::parser::{inst_site, int_site, Arm, BinOp, Block, EnumDef, Expr, ExprKind, FnDef, IntTy, Lit, Param, Pat, Program, Stmt, StructDef, Type, TypeParam};
use crate::testlower::{walk_block, Visit};
use crate::types::{builtin_error_meta, is_error_meta_intrinsic, is_synthetic_error_meta_fn, norm_error_name, resolve_error_impl_meta, ErrorMeta};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

// ----- registry (lane 035 S6, R-TRT-11): a `const` dense table of named functions -----
//
// `registry R: Registry[Int, fn(P): Res with E] { 1 => f, 2 => g };` becomes the function `R$call(key, args) :
// Option[Res]`, a match on the key whose arm for each entry calls the entry directly and wraps the result in `Some`, and
// whose default arm is `None`; `Option[Res]` is the builtin `Option` (lane 116). A call
// `R.call(k, args)` becomes `R$call(k, args)`. The generated function declares the effects of `F`, so a caller must
// declare them (E0301), and an entry with more effects than `F` is E0301 inside the generated body. The entry signatures
// are checked here (E0612). The interpreter, the MIR and the C emitter see only direct calls.

/// The name of the generated function of registry `reg`.
fn registry_call(reg: &str) -> String {
    format!("{}$call", reg)
}

/// Equality of two types as written, ignoring the source parameter and the region.
fn same_shape(a: &Type, b: &Type) -> bool {
    a.name == b.name && a.args.len() == b.args.len() && a.args.iter().zip(&b.args).all(|(x, y)| same_shape(x, y))
}

/// The first region named by `t` or by any type argument of it (`T@a` names `a`, a bare `T@` names the empty region).
fn names_region(t: &Type) -> Option<String> {
    t.region.clone().or_else(|| t.args.iter().find_map(names_region))
}

/// E0202: a registry call is indirect, so a region in an entry's signature (`entry`) or in the registry's own function
/// type (`None`) would let a value leave its arena (R-REG-2, R-TRT-9). Lane 450 (B-654).
fn region_err(reg: &str, entry: Option<&String>, region: &str, line: usize) -> String {
    let what = match entry {
        Some(f) => format!("the entry `{}` names", f),
        None => "its function type names".to_string(),
    };
    let region = if region.is_empty() { "of its holder".to_string() } else { format!("`{}`", region) };
    format!(
        "error[E0202]: registry `{}`: {} the region {} in its signature; a registry call is indirect, so its result would leave the arena (R-REG-2, R-TRT-9) at line {}",
        reg, what, region, line
    )
}

/// Rewrites `R.call(k, args)` to `R$call(k, args)` in a block, scope by scope: a name bound by a `let`, `var`, a
/// pattern or a parameter in scope (`shadow`) is not the registry (lane 035 review, B1).
fn rewrite_reg_block(b: &mut Block, regs: &HashSet<String>, shadow: &mut Vec<String>) {
    let depth = shadow.len();
    for s in b.stmts.iter_mut() {
        match s {
            Stmt::IndexAssign { index, value, .. } => {
                rewrite_reg_expr(index, regs, shadow);
                rewrite_reg_expr(value, regs, shadow);
            }
            Stmt::Let { name, value, .. } | Stmt::Var { name, value, .. } => {
                rewrite_reg_expr(value, regs, shadow);
                shadow.push(name.clone());
            }
            Stmt::LetPair { tx, rx, value, .. } => {
                rewrite_reg_expr(value, regs, shadow);
                shadow.push(tx.clone());
                shadow.push(rx.clone());
            }
            Stmt::LetFields { fields, value, .. } => {
                rewrite_reg_expr(value, regs, shadow);
                shadow.extend(fields.iter().cloned());
            }
            Stmt::Assign { value, .. } | Stmt::SetVar { value, .. } => rewrite_reg_expr(value, regs, shadow),
            Stmt::Expr(e) | Stmt::Discard(e) | Stmt::Return(e, _) => rewrite_reg_expr(e, regs, shadow),
            Stmt::While { cond, body, .. } => {
                rewrite_reg_expr(cond, regs, shadow);
                rewrite_reg_block(body, regs, shadow);
            }
            Stmt::Break(_) | Stmt::Continue(_) => {}
        }
    }
    if let Some(t) = b.tail.as_mut() {
        rewrite_reg_expr(t, regs, shadow);
    }
    shadow.truncate(depth);
}

fn rewrite_reg_expr(e: &mut Expr, regs: &HashSet<String>, shadow: &mut Vec<String>) {
    match &mut e.kind {
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Var(_) => {}
        ExprKind::Index { base, index } => {
            rewrite_reg_expr(base, regs, shadow);
            rewrite_reg_expr(index, regs, shadow);
        }
        ExprKind::VecLit(elems) => {
            for a in elems.iter_mut() {
                rewrite_reg_expr(a, regs, shadow);
            }
        }
        ExprKind::Call { args, .. } | ExprKind::Spawn { args, .. } | ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } => {
            for a in args.iter_mut() {
                rewrite_reg_expr(a, regs, shadow);
            }
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            rewrite_reg_expr(lhs, regs, shadow);
            rewrite_reg_expr(rhs, regs, shadow);
        }
        ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _) => rewrite_reg_expr(x, regs, shadow),
        ExprKind::Decode { arg, .. } | ExprKind::Field { base: arg, .. } => rewrite_reg_expr(arg, regs, shadow),
        ExprKind::If { cond, then, els } => {
            rewrite_reg_expr(cond, regs, shadow);
            rewrite_reg_block(then, regs, shadow);
            if let Some(b) = els {
                rewrite_reg_block(b, regs, shadow);
            }
        }
        ExprKind::Block(b) | ExprKind::TryBlock(b) => rewrite_reg_block(b, regs, shadow),
        ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => {
            for (_, f) in fields.iter_mut() {
                rewrite_reg_expr(f, regs, shadow);
            }
        }
        ExprKind::Arena { budget, block, .. } => {
            if let Some(b) = budget {
                rewrite_reg_expr(b, regs, shadow);
            }
            rewrite_reg_block(block, regs, shadow);
        }
        ExprKind::With { name, value, body, .. } => {
            rewrite_reg_expr(value, regs, shadow);
            shadow.push(name.clone());
            rewrite_reg_block(body, regs, shadow);
            shadow.pop();
        }
        ExprKind::Method { recv, args, .. } => {
            rewrite_reg_expr(recv, regs, shadow);
            for a in args.iter_mut() {
                rewrite_reg_expr(a, regs, shadow);
            }
        }
        ExprKind::Match { scrut, arms } => {
            rewrite_reg_expr(scrut, regs, shadow);
            for a in arms.iter_mut() {
                let depth = shadow.len();
                pat_binders(&a.pat, shadow);
                rewrite_reg_expr(&mut a.body, regs, shadow);
                shadow.truncate(depth);
            }
        }
        ExprKind::Select { arms, .. } => {
            for a in arms.iter_mut() {
                match &mut a.kind {
                    crate::parser::SelectArmKind::Recv { chan, .. } => rewrite_reg_expr(chan, regs, shadow),
                    crate::parser::SelectArmKind::Send { chan, val } => {
                        rewrite_reg_expr(chan, regs, shadow);
                        rewrite_reg_expr(val, regs, shadow);
                    }
                    crate::parser::SelectArmKind::CtxDone { ctx, .. } => rewrite_reg_expr(ctx, regs, shadow),
                    crate::parser::SelectArmKind::After(ms) => rewrite_reg_expr(ms, regs, shadow),
                    crate::parser::SelectArmKind::Default => {}
                }
                let depth = shadow.len();
                match &a.kind {
                    crate::parser::SelectArmKind::Recv { bind, .. }
                    | crate::parser::SelectArmKind::CtxDone { bind, .. }
                        if bind != "_" =>
                    {
                        shadow.push(bind.clone())
                    }
                    _ => {}
                }
                rewrite_reg_expr(&mut a.body, regs, shadow);
                shadow.truncate(depth);
            }
        }
        ExprKind::Is { scrut, pat, .. } => {
            rewrite_reg_expr(scrut, regs, shadow);
            pat_binders(pat, shadow);
        }
    }
    // The call itself, after its parts (a registry name that is not shadowed here).
    let target = match &e.kind {
        ExprKind::Method { recv, name, .. } if name.as_str() == "call" => match &recv.kind {
            ExprKind::Var(r) if regs.contains(r) && !shadow.contains(r) => Some(r.clone()),
            _ => None,
        },
        _ => None,
    };
    let Some(reg) = target else { return };
    if let ExprKind::Method { args, .. } = std::mem::replace(&mut e.kind, ExprKind::Bool(false)) {
        e.kind = ExprKind::Call { name: registry_call(&reg), args, inst: inst_site() };
    }
}

fn pat_binders(p: &Pat, shadow: &mut Vec<String>) {
    match p {
        Pat::Bind(n) if n != "_" => shadow.push(n.clone()),
        Pat::Variant { binds, .. } => shadow.extend(binds.iter().filter(|b| b.as_str() != "_").cloned()),
        _ => {}
    }
}

/// Lowers the registries of the program (see above). Returns the diagnostics (E0612) when an entry or a key is wrong;
/// the program is changed only when it is valid.
pub fn lower_registries(prog: &mut Program) -> Result<(), Vec<String>> {
    if prog.registries.is_empty() {
        return Ok(());
    }
    let mut errs: Vec<String> = Vec::new();
    let mut names: HashSet<String> = HashSet::new();
    for reg in &prog.registries {
        let at = |msg: String| format!("error[E0612]: {} at line {}", msg, reg.line);
        // A registry name is its own: no other registry, function, struct or enum has it (lane 035 review, B4).
        let taken = prog.fns.iter().any(|g| g.name == reg.name)
            || prog.structs.iter().any(|s| s.name == reg.name)
            || prog.enums.iter().any(|e| e.name == reg.name);
        if !names.insert(reg.name.clone()) || taken {
            errs.push(at(format!("registry `{}` has a name that is already used", reg.name)));
        }
        if !(reg.key.name == "Int" && reg.key.args.is_empty()) {
            errs.push(at(format!("registry `{}`: the key type must be Int", reg.name)));
        }
        if matches!(reg.ret.name.as_str(), "unique" | "borrow" | "var" | "dyn") {
            errs.push(at(format!("registry `{}`: the result of its function type must be a plain type", reg.name)));
        }
        if reg.entries.is_empty() {
            errs.push(at(format!("registry `{}` is empty", reg.name)));
        }
        // The function type of a registry cannot name a region: `R$call` is typed from it (lane 450, B-654).
        if let Some(r) = reg.params.iter().chain(std::iter::once(&reg.ret)).find_map(names_region) {
            errs.push(region_err(&reg.name, None, &r, reg.line));
        }
        let mut seen: HashSet<i64> = HashSet::new();
        for (k, f, line) in &reg.entries {
            let here = |msg: String| format!("error[E0612]: {} at line {}", msg, line);
            match k {
                Lit::Int(n) => {
                    if !seen.insert(*n) {
                        errs.push(here(format!("registry `{}`: key {} is listed twice", reg.name, n)));
                    }
                }
                _ => errs.push(here(format!("registry `{}`: a key must be an integer literal", reg.name))),
            }
            match prog.fns.iter().find(|g| g.name == *f) {
                None => errs.push(here(format!("registry `{}`: `{}` is not a function", reg.name, f))),
                Some(g) => {
                    let sig = g.tparams.is_empty()
                        && !g.infer_ret
                        && g.params.len() == reg.params.len()
                        && g.params.iter().zip(&reg.params).all(|(p, q)| same_shape(&p.ty, q))
                        && g.ret.as_ref().is_some_and(|r| same_shape(r, &reg.ret));
                    if !sig {
                        errs.push(here(format!("registry `{}`: `{}` does not have the function type of the registry", reg.name, f)));
                    }
                    // `same_shape` ignores regions, so an entry that names one is refused here, not carried by `R$call`.
                    if let Some(r) = g.params.iter().map(|p| &p.ty).chain(g.ret.as_ref()).find_map(names_region) {
                        errs.push(region_err(&reg.name, Some(f), &r, *line));
                    }
                }
            }
        }
    }
    if !errs.is_empty() {
        return Err(errs);
    }

    // `R.call(k, args)` becomes `R$call(k, args)`, unless `R` is a local name or parameter in scope (lane 035 review, B1).
    let regs: HashSet<String> = prog.registries.iter().map(|r| r.name.clone()).collect();
    for f in prog.fns.iter_mut() {
        let mut shadow: Vec<String> = f.params.iter().map(|p| p.name.clone()).collect();
        rewrite_reg_block(&mut f.body, &regs, &mut shadow);
    }
    for t in prog.tests.iter_mut() {
        let mut shadow: Vec<String> = Vec::new();
        rewrite_reg_block(&mut t.body, &regs, &mut shadow);
    }

    // The generated functions: `R$call(__key: Int, __a0: P0, ...): Option[Res]` with the effects of `F`.
    for reg in prog.registries.clone() {
        let argnames: Vec<String> = (0..reg.params.len()).map(|i| format!("__a{}", i)).collect();
        let mut params = vec![Param { name: "__key".to_string(), ty: Type { name: "Int".to_string(), args: Vec::new(), source: None, region: None }, read: false }];
        for (n, t) in argnames.iter().zip(reg.params.iter()) {
            params.push(Param { name: n.clone(), ty: t.clone(), read: false });
        }
        let mut arms: Vec<Arm> = reg
            .entries
            .iter()
            .map(|(k, f, line)| {
                let args = argnames.iter().map(|n| Expr { line: *line, kind: ExprKind::Var(n.clone()) }).collect();
                let call = Expr { line: *line, kind: ExprKind::Call { name: f.clone(), args, inst: inst_site() } };
                let some = Expr { line: *line, kind: ExprKind::Call { name: "Some".to_string(), args: vec![call], inst: inst_site() } };
                Arm { pat: Pat::Lit(k.clone(), int_site()), body: some, line: *line }
            })
            .collect();
        let none = Expr { line: reg.line, kind: ExprKind::Call { name: "None".to_string(), args: Vec::new(), inst: inst_site() } };
        arms.push(Arm { pat: Pat::Wild, body: none, line: reg.line });
        let scrut = Expr { line: reg.line, kind: ExprKind::Var("__key".to_string()) };
        let body = Expr { line: reg.line, kind: ExprKind::Match { scrut: Box::new(scrut), arms } };
        prog.fns.push(FnDef {
            name: registry_call(&reg.name),
            pkg: String::new(),
            read_default: false,
            tparams: Vec::new(),
            is_pub: false,
            idempotent: false,
            nocancel: false,
            params,
            ret: Some(Type { name: "Option".to_string(), args: vec![reg.ret.clone()], source: None, region: None }),
            infer_ret: false,
            effects: Some(reg.effects.clone()),
            body: Block { stmts: Vec::new(), tail: Some(Box::new(body)) },
            attrs: Vec::new(),
            bodyless: false,
            impl_method: false,
            line: reg.line,
        });
    }
    Ok(())
}

// ----- dyn (lane 035 S3, R-TRT-9): a sealed trait object is the enum `Trait$dyn`, one variant per implementor -----
//
// The checker marks each implicit coercion by a call named `dyn` whose site holds the declared type and then the
// implementor (`insert_coercions` makes the calls, the checker fills the sites). Here the calls become variant
// constructors, a method call on a `dyn` becomes a match over the implementors that calls `Trait::m[T]`, and every
// `dyn` type becomes the enum. The interpreter, the MIR and the C emitter then see only enums and calls.

/// The enum that stands for `dyn Trait`.
fn dyn_enum(trait_name: &str) -> String {
    format!("{}$dyn", trait_name)
}

/// `Some(trait)` for `dyn Trait`, `unique dyn Trait` or `borrow dyn Trait`: the sites where a coercion is written.
fn dyn_trait(t: &Type) -> Option<String> {
    match t.name.as_str() {
        "dyn" if t.args.len() == 1 => Some(t.args[0].name.clone()),
        "unique" | "borrow" if t.args.len() == 1 => dyn_trait(&t.args[0]),
        _ => None,
    }
}

/// `t` with each `dyn Trait` replaced by the enum `Trait$dyn`; the modes around it are kept.
fn lower_type(t: &Type, direct: &HashMap<String, String>) -> Type {
    if t.name == "dyn" && t.args.len() == 1 {
        return Type { name: direct.get(&t.args[0].name).cloned().unwrap_or_else(|| dyn_enum(&t.args[0].name)), args: Vec::new(), source: None, region: None };
    }
    Type { name: t.name.clone(), args: t.args.iter().map(|a| lower_type(a, direct)).collect(), source: t.source.clone(), region: t.region.clone() }
}

/// Wraps a value of the declared type `t` in the coercion call (`dyn` whose site is `[t]`). A value under an `if`,
/// a block or a `match` is wrapped at each branch, so the value of each branch is the coerced one.
fn coerce_into(e: &mut Expr, t: &Type) {
    match &mut e.kind {
        ExprKind::If { then, els, .. } => {
            coerce_tail(then, t);
            if let Some(b) = els {
                coerce_tail(b, t);
            }
        }
        ExprKind::Block(b) | ExprKind::With { body: b, .. } => coerce_tail(b, t),
        ExprKind::Match { arms, .. } => {
            for a in arms.iter_mut() {
                coerce_into(&mut a.body, t);
            }
        }
        ExprKind::Select { arms, .. } => {
            for a in arms.iter_mut() {
                coerce_into(&mut a.body, t);
            }
        }
        _ => {
            let line = e.line;
            let inner = std::mem::replace(e, Expr { line, kind: ExprKind::Bool(false) });
            let site = inst_site();
            *site.borrow_mut() = Some(vec![t.clone()]);
            e.kind = ExprKind::Call { name: "dyn".to_string(), args: vec![inner], inst: site };
        }
    }
}

fn coerce_tail(b: &mut Block, t: &Type) {
    if let Some(tail) = b.tail.as_mut() {
        coerce_into(tail, t);
    }
}

/// An internal, typed place projection. MIR treats binding a payload from a
/// named owner as a move. Project the place through a borrow confined to
/// this tag test so every backend sees a borrowed scrutinee.
const PATTERN_READ: &str = "#pattern_read";

fn pattern_read(name: String, ty: Type) -> FnDef {
    let param = simple_type("borrow", vec![ty]);
    let mut ret = param.clone();
    ret.source = Some("x".into());
    FnDef {
        name, pkg: String::new(), read_default: false, tparams: Vec::new(),
        is_pub: false, idempotent: false, nocancel: false,
        params: vec![Param { name: "x".into(), ty: param, read: false }],
        ret: Some(ret), infer_ret: false, effects: Some(Vec::new()),
        body: Block {
            stmts: Vec::new(),
            tail: Some(Box::new(Expr { line: 0, kind: ExprKind::Var("x".into()) })),
        },
        attrs: Vec::new(), bodyless: false, impl_method: false, line: 0,
    }
}

/// Builds a synthetic generic stub for one of the three pure compile-time `ErrorMeta` intrinsics.
/// Inserted before `checker::check` when referenced and not shadowed by a user function, then folded away in `monomorphize`.
fn synthetic_error_meta_fn(name: &str) -> FnDef {
    let (ret_ty, dummy_lit) = match name {
        "error_code" => ("Str", ExprKind::Str(String::new())),
        _ => ("Bool", ExprKind::Bool(false)),
    };
    FnDef {
        name: name.to_string(),
        pkg: String::new(),
        read_default: false,
        tparams: vec![TypeParam {
            name: "E".to_string(),
            bounds: vec!["Error".to_string()],
        }],
        is_pub: false,
        idempotent: true,
        nocancel: false,
        params: Vec::new(),
        ret: Some(Type {
            name: ret_ty.to_string(),
            args: Vec::new(),
            source: None,
            region: None,
        }),
        infer_ret: false,
        effects: Some(Vec::new()),
        body: Block {
            stmts: Vec::new(),
            tail: Some(Box::new(Expr { line: 0, kind: dummy_lit })),
        },
        attrs: Vec::new(),
        bodyless: false,
        impl_method: false,
        line: 0,
    }
}

/// The coercion sites of the program (R-TRT-9): a `let` or `var` with a `dyn` type, a `return` or tail of a function
/// with a `dyn` result, and an argument of a function whose parameter is a `dyn`. The checker then types each one.
/// Also registers synthetic pure generic stubs for referenced `error_code` / `error_retryable` / `error_personal`
/// intrinsics when not shadowed by a user function.
pub fn insert_coercions(prog: &mut Program) {
    struct Sites {
        params: HashMap<String, Vec<Type>>,
        ret: Option<Type>,
        used_error_meta: HashSet<String>,
    }
    impl Visit for Sites {
        fn expr(&mut self, e: &mut Expr) {
            if let ExprKind::Call { name, args, .. } = &mut e.kind {
                if name == "dyn" {
                    return;
                }
                if is_error_meta_intrinsic(name) {
                    self.used_error_meta.insert(name.clone());
                }
                if let Some(ps) = self.params.get(name.as_str()) {
                    for (a, p) in args.iter_mut().zip(ps.iter()) {
                        if dyn_trait(p).is_some() {
                            coerce_into(a, p);
                        }
                    }
                }
            }
        }
        fn block(&mut self, b: &mut Block) {
            for s in b.stmts.iter_mut() {
                match s {
                    Stmt::Let { ty: Some(t), value, .. } | Stmt::Var { ty: Some(t), value, .. } if dyn_trait(t).is_some() => {
                        coerce_into(value, t)
                    }
                    Stmt::Return(e, _) => {
                        if let Some(r) = self.ret.clone().filter(|r| dyn_trait(r).is_some()) {
                            coerce_into(e, &r);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    let params: HashMap<String, Vec<Type>> = prog.fns.iter().map(|f| (f.name.clone(), f.params.iter().map(|p| p.ty.clone()).collect())).collect();
    let mut sites = Sites { params, ret: None, used_error_meta: HashSet::new() };
    for f in prog.fns.iter_mut() {
        sites.ret = f.ret.clone();
        if let (Some(r), Some(tail)) = (f.ret.clone().filter(|r| dyn_trait(r).is_some()), f.body.tail.as_mut()) {
            coerce_into(tail, &r);
        }
        crate::testlower::walk_block(&mut f.body, &mut sites);
    }
    sites.ret = None;
    for t in prog.tests.iter_mut() {
        crate::testlower::walk_block(&mut t.body, &mut sites);
    }
    for iname in ["error_code", "error_retryable", "error_personal"] {
        if sites.used_error_meta.contains(iname) && !prog.fns.iter().any(|f| f.name == iname) {
            prog.fns.push(synthetic_error_meta_fn(iname));
        }
    }
}

// Wrapping a borrowed unique operand in an ordinary variant would move it.
// Specialize the receiving function instead, so all engines see a plain
// borrow of the concrete type. Keep identity coercions for owned dyn values.
fn specialize_unique_lends(prog: &mut Program, multi: &HashSet<String>) {
    if multi.is_empty() {
        return;
    }
    let unique: HashSet<String> = prog
        .structs
        .iter()
        .filter(|s| s.unique)
        .map(|s| s.name.clone())
        .chain(prog.enums.iter().filter(|e| e.unique).map(|e| e.name.clone()))
        .collect();
    if unique.is_empty() {
        return;
    }
    struct Lends<'a> {
        multi: &'a HashSet<String>,
        unique: &'a HashSet<String>,
        signatures: &'a HashMap<String, FnDef>,
        received: HashMap<String, String>,
        queued: HashSet<String>,
        pending: VecDeque<(String, String, Vec<(usize, String)>)>,
    }
    impl Visit for Lends<'_> {
        fn expr(&mut self, e: &mut Expr) {
            if let ExprKind::Method { recv, args, site, .. } = &mut e.kind {
                let ExprKind::Var(param) = &recv.kind else { return };
                let Some(ty) = self.received.get(param) else { return };
                let Some(target) = site.borrow().as_deref().and_then(|t| t.strip_suffix("[dyn]")).map(str::to_owned) else {
                    return;
                };
                let mut all = vec![(**recv).clone()];
                all.append(args);
                e.kind = ExprKind::Call {
                    name: format!("{target}[{ty}]"),
                    args: all,
                    inst: inst_site(),
                };
                return;
            }
            let ExprKind::Call { name, args, .. } = &mut e.kind else { return };
            if !self.signatures.contains_key(name) {
                return;
            }
            let mut bindings = Vec::new();
            for (i, arg) in args.iter_mut().enumerate() {
                let ExprKind::Call {
                    name: op,
                    args: wrapped,
                    inst,
                } = &mut arg.kind
                else {
                    continue;
                };
                if op != "dyn" || wrapped.len() != 1 {
                    continue;
                }
                let Some(ts) = inst.borrow().clone() else { continue };
                let Some(target) = ts.first().filter(|t| t.name == "borrow") else {
                    continue;
                };
                if !dyn_trait(target).is_some_and(|tr| self.multi.contains(&tr)) {
                    continue;
                }
                let actual = match &wrapped[0].kind {
                    ExprKind::Var(param) if self.received.contains_key(param) => &self.received[param],
                    _ => match ts.get(1) {
                        Some(t) if self.unique.contains(&t.name) => &t.name,
                        _ => continue,
                    },
                };
                bindings.push((i, actual.clone()));
                *arg = wrapped.remove(0);
            }
            if bindings.is_empty() {
                return;
            }
            let original = name.clone();
            for (i, ty) in &bindings {
                name.push_str(&format!("#lend{i}_{}_{ty}", ty.len()));
            }
            if self.queued.insert(name.clone()) {
                self.pending.push_back((original, name.clone(), bindings));
            }
        }
    }
    let signatures: HashMap<_, _> = prog
        .fns
        .iter()
        .filter(|f| {
            f.params
                .iter()
                .any(|p| p.ty.name == "borrow" && dyn_trait(&p.ty).is_some_and(|tr| multi.contains(&tr)))
        })
        .map(|f| (f.name.clone(), f.clone()))
        .collect();
    let mut pass = Lends {
        multi,
        unique: &unique,
        signatures: &signatures,
        received: HashMap::new(),
        queued: HashSet::new(),
        pending: VecDeque::new(),
    };
    for f in &mut prog.fns {
        walk_block(&mut f.body, &mut pass);
    }
    for t in &mut prog.tests {
        walk_block(&mut t.body, &mut pass);
    }
    while let Some((old, new, bindings)) = pass.pending.pop_front() {
        let mut f = signatures[&old].clone();
        f.name = new;
        f.is_pub = false;
        pass.received.clear();
        for (i, ty) in bindings {
            let p = &mut f.params[i];
            p.ty = simple_type("borrow", vec![simple_type(&ty, vec![])]);
            pass.received.insert(p.name.clone(), ty);
        }
        walk_block(&mut f.body, &mut pass);
        prog.fns.push(f);
    }
}

/// Lowers the `dyn` forms of the program (lane 035 S3): one enum `Trait$dyn` per sealed trait with its implementors as
/// variants, each coercion call becomes its variant constructor (or the value itself, for the identity), each method
/// call on a `dyn` becomes a match whose arm calls `Trait::m[Type]`, and every `dyn` type becomes the enum.
fn lower_dyn(prog: &mut Program) {
    if prog.traits.is_empty() { return; }
    // Restrict an open port to the concrete types actually coerced to it. When a single
    // adapter reaches the program we can erase the wrapper and dispatch directly.
    #[derive(Default)]
    struct Active(HashMap<String, BTreeSet<String>>, HashSet<String>);
    impl Visit for Active {
        fn expr(&mut self, e: &mut Expr) {
            if let ExprKind::Call { name, inst, .. } = &e.kind {
                if name != "dyn" { return; }
                let site = inst.borrow();
                if let Some(ts) = site.as_ref() {
                    if let (Some(tr), Some(impl_ty)) = (ts.first().and_then(dyn_trait), ts.get(1)) {
                        if ts[0].name != "borrow" { self.1.insert(tr.clone()); }
                        if !impl_ty.name.is_empty() {
                            self.0.entry(tr).or_default().insert(impl_ty.name.clone());
                        }
                    }
                }
            }
        }
    }
    let mut active = Active::default();
    // Unused helpers also need a representable signature in both C backends.
    // Record open ports mentioned by declarations separately from coercions.
    fn declared(ty: &Type, seen: &mut HashSet<String>) {
        if ty.name == "dyn" {
            if let Some(port) = ty.args.first() { seen.insert(port.name.clone()); }
        }
        for arg in &ty.args { declared(arg, seen); }
    }
    let mut ports = HashSet::new();
    for f in &mut prog.fns {
        for ty in f.params.iter().map(|p| &p.ty).chain(f.ret.iter()) { declared(ty, &mut ports); }
        walk_block(&mut f.body, &mut active);
    }
    for s in &prog.structs {
        for (_, ty) in &s.fields { declared(ty, &mut ports); }
    }
    for en in &prog.enums {
        for (_, ts) in &en.variants {
            for ty in ts { declared(ty, &mut ports); }
        }
    }
    for t in &mut prog.tests { walk_block(&mut t.body, &mut active); }
    let multi = prog.traits.iter().filter(|tr| !tr.sealed && active.0.get(&tr.name).is_some_and(|types|types.len()>1))
        .map(|tr|tr.name.clone()).collect();
    specialize_unique_lends(prog,&multi);
    let shadowed: HashSet<String> = prog.enums.iter().map(|e| e.name.clone()).collect();
    let mut impls = HashMap::new();
    let mut direct = HashMap::new();
    for tr in &prog.traits {
        let s = &tr.name;
        let list: Vec<String> = if tr.sealed || (!active.0.contains_key(s) && ports.contains(s)) {
            prog.trait_impls.iter().filter(|ti| &ti.trait_name == s).map(|ti| ti.type_name.clone()).collect()
        } else {
            let Some(types) = active.0.get(s) else { continue };
            types.iter().cloned().collect()
        };
        if !tr.sealed && list.len() == 1 {
            direct.insert(s.clone(), list[0].clone());
            continue;
        }
        if !list.is_empty() || !tr.sealed {
            prog.enums.push(EnumDef {
                borrowed_port: !tr.sealed && !active.1.contains(s),
                tparams: Vec::new(),
                name: dyn_enum(s),
                unique: false,
                variants: list.iter().map(|t| (t.clone(), vec![Type { name: t.clone(), args: Vec::new(), source: None, region: None }])).collect(),
                line: 0,
            });
        }
        impls.insert(s.clone(), list);
    }
    struct Lower<'a> {
        direct: &'a HashMap<String, String>,
        impls: HashMap<String, Vec<String>>,
        shadowed: HashSet<String>,
        next: usize,
    }
    impl Lower<'_> {
        /// Lane 454 (B-870): a variant pattern the user wrote with the name of a sealed trait (`Shape::Sq(s)`) names the enum
        /// `Shape$dyn`, like the arms generated below. An empty `ty` (the unqualified spelling) and any other name stay as they are.
        fn qualify(&self, pat: &mut Pat) {
            if let Pat::Variant { ty, .. } = pat {
                if !self.shadowed.contains(ty.as_str()) && self.impls.get(ty.as_str()).is_some_and(|list| !list.is_empty()) {
                    *ty = dyn_enum(ty);
                }
            }
        }
    }
    impl Visit for Lower<'_> {
        fn expr(&mut self, e: &mut Expr) {
            let line = e.line;
            match &mut e.kind {
                ExprKind::Match { arms, .. } => arms.iter_mut().for_each(|a| self.qualify(&mut a.pat)),
                ExprKind::Is { pat, .. } => self.qualify(pat),
                _ => {}
            }
            match &e.kind {
                ExprKind::Call { name, inst, .. } if name == "dyn" => {
                    let site = inst.borrow().clone().unwrap_or_default();
                    let implementor = site.get(1).map(|t| t.name.clone()).unwrap_or_default();
                    let trait_name = site.first().and_then(dyn_trait).unwrap_or_default();
                    let ExprKind::Call { mut args, .. } = std::mem::replace(&mut e.kind, ExprKind::Bool(false)) else { return };
                    let inner = args.remove(0);
                    if implementor.is_empty() || self.direct.contains_key(&trait_name) {
                        *e = inner;
                    } else {
                        e.kind = ExprKind::Variant { ty: dyn_enum(&trait_name), name: implementor, args: vec![inner] };
                    }
                }
                ExprKind::Method { site, .. } => {
                    let Some(target) = site.borrow().clone().filter(|t| t.ends_with("[dyn]")) else { return };
                    let trait_name = target.split("::").next().unwrap_or_default().to_string();
                    let method = target.split("::").nth(1).and_then(|m| m.split('[').next()).unwrap_or_default().to_string();
                    let ExprKind::Method { recv, args, .. } = std::mem::replace(&mut e.kind, ExprKind::Bool(false)) else { return };
                    if let Some(ty) = self.direct.get(&trait_name) {
                        let mut all = vec![*recv];
                        all.extend(args);
                        e.kind = ExprKind::Call { name: format!("{trait_name}::{method}[{ty}]"), args: all, inst: inst_site() };
                        return;
                    }
                    // `dyn#N` cannot be a user identifier (the `#` is lexed only in generated names), so no user variable is captured (lane 035 review, B2).
                    let binder = format!("dyn#{}", self.next);
                    self.next += 1;
                    let arms: Vec<Arm> = self
                        .impls
                        .get(&trait_name)
                        .into_iter()
                        .flatten()
                        .map(|t| {
                            let mut all = vec![Expr { line, kind: ExprKind::Var(binder.clone()) }];
                            all.extend(args.iter().cloned());
                            let call = Expr { line, kind: ExprKind::Call { name: format!("{}::{}[{}]", trait_name, method, t), args: all, inst: inst_site() } };
                            Arm { pat: Pat::Variant { ty: dyn_enum(&trait_name), name: t.clone(), binds: vec![binder.clone()] }, body: call, line }
                        })
                        .collect();
                    e.kind = ExprKind::Match { scrut: recv, arms };
                }
                _ => {}
            }
        }
        fn block(&mut self, b: &mut Block) {
            for s in b.stmts.iter_mut() {
                if let Stmt::Let { ty: Some(t), .. } | Stmt::Var { ty: Some(t), .. } = s {
                    *t = lower_type(t, self.direct);
                }
            }
        }
    }
    for f in prog.fns.iter_mut() {
        for p in f.params.iter_mut() {
            p.ty = lower_type(&p.ty, &direct);
        }
        f.ret = f.ret.as_ref().map(|t| lower_type(t, &direct));
        walk_block(&mut f.body, &mut Lower { direct: &direct, impls: impls.clone(), shadowed: shadowed.clone(), next: 0 });
    }
    for t in prog.tests.iter_mut() {
        walk_block(&mut t.body, &mut Lower { direct: &direct, impls: impls.clone(), shadowed: shadowed.clone(), next: 0 });
    }
    // lane 129 (B-649): the trait's own method signatures too, so the instance recheck compares an impl (lowered above) with them.
    for tr in prog.traits.iter_mut() {
        for m in tr.methods.iter_mut() {
            for p in m.params.iter_mut() {
                p.ty = lower_type(&p.ty, &direct);
            }
            m.ret = m.ret.as_ref().map(|t| lower_type(t, &direct));
        }
    }
    for s in prog.structs.iter_mut() {
        for (_, t) in s.fields.iter_mut() {
            *t = lower_type(t, &direct);
        }
    }
    for e in prog.enums.iter_mut() {
        for (_, payload) in e.variants.iter_mut() {
            for t in payload.iter_mut() {
                *t = lower_type(t, &direct);
            }
        }
    }
}

/// What `--emit-mono-stats` prints: each generic function with its number of instances, in source order.
pub struct MonoStats {
    pub generics: Vec<(String, usize)>,
    pub total: usize,
}

/// The name of an instance: `max[Int]`, `pair[Int,Str]`. `mangle_names` in cgen.rs makes it a valid C name.
pub(crate) fn instance_name(generic: &str, targs: &[Type]) -> String {
    let parts: Vec<String> = targs.iter().map(type_text).collect();
    format!("{}[{}]", generic, parts.join(","))
}

/// A type as written in an instance name.
pub(crate) fn type_text(t: &Type) -> String {
    if t.args.is_empty() {
        t.name.clone()
    } else {
        let parts: Vec<String> = t.args.iter().map(type_text).collect();
        format!("{}[{}]", t.name, parts.join(","))
    }
}

/// `t` with each type parameter of `env` replaced by its type.
fn subst_type(t: &Type, env: &HashMap<String, Type>) -> Type {
    if t.args.is_empty() {
        if let Some(c) = env.get(&t.name) {
            return c.clone();
        }
    }
    Type { name: t.name.clone(), args: t.args.iter().map(|a| subst_type(a, env)).collect(), source: t.source.clone(), region: t.region.clone() }
}

fn peel_wrapper_ty(t: &Type) -> &Type {
    if matches!(t.name.as_str(), "borrow" | "unique" | "var" | "own") && t.args.len() == 1 {
        peel_wrapper_ty(&t.args[0])
    } else {
        t
    }
}

fn conv_key_mono(t: &Type) -> Option<String> {
    let inner = peel_wrapper_ty(t);
    if inner.name == "Str" {
        return Some("String".to_string());
    }
    if inner.args.is_empty() {
        Some(inner.name.clone())
    } else {
        None
    }
}

fn unify_type_pattern(pat: &Type, arg: &Type, tparams: &HashSet<String>, out: &mut HashMap<String, Type>) {
    let p = peel_wrapper_ty(pat);
    let a = peel_wrapper_ty(arg);
    if p.args.is_empty() && tparams.contains(&p.name) {
        out.entry(p.name.clone()).or_insert_with(|| a.clone());
        return;
    }
    if p.name == a.name && p.args.len() == a.args.len() {
        for (pa, aa) in p.args.iter().zip(a.args.iter()) {
            unify_type_pattern(pa, aa, tparams, out);
        }
    }
}

fn simple_type(name: &str, args: Vec<Type>) -> Type {
    Type { name: name.to_string(), args, source: None, region: None }
}

/// The instances a body asks for: (generic name, its type arguments), and the rewriting of one body under `env`.
struct Rewrite<'a> {
    env: &'a HashMap<String, Type>,
    error_meta: &'a HashMap<String, ErrorMeta>,
    user_shadowed: &'a HashSet<String>,
    fn_defs: &'a HashMap<String, FnDef>,
    fn_tparams: &'a HashMap<String, Vec<String>>,
    converts: &'a HashMap<(String, String), String>,
    struct_fields: &'a HashMap<String, HashMap<String, Type>>,
    enum_variants: &'a HashMap<String, HashMap<String, Vec<Type>>>,
    locals: HashMap<String, Type>,
    requests: Vec<(String, Vec<Type>)>,
    rewritten_spawns: usize,
}

impl Rewrite<'_> {
    fn resolve_site(site: &crate::parser::TraitSite, env: &HashMap<String, Type>) -> Option<String> {
        let target = site.borrow().clone()?;
        Some(match target.rsplit_once('[') {
            Some((head, p)) => match env.get(p.trim_end_matches(']')) {
                Some(c) => format!("{}[{}]", head, c.name),
                None => target.clone(),
            },
            None => target.clone(),
        })
    }

    fn infer_expr_ty(&self, e: &Expr) -> Option<Type> {
        match &e.kind {
            ExprKind::Int(..) => Some(simple_type("Int", vec![])),
            ExprKind::Float(_) => Some(simple_type("Float", vec![])),
            ExprKind::Str(_) => Some(simple_type("Str", vec![])),
            ExprKind::Bool(_) => Some(simple_type("Bool", vec![])),
            ExprKind::Var(n) => {
                if let Some(t) = self.locals.get(n) {
                    return Some(t.clone());
                }
                if let Some(f) = self.fn_defs.get(n) {
                    let mut args: Vec<Type> = f.params.iter().map(|p| p.ty.clone()).collect();
                    args.push(f.ret.clone().unwrap_or_else(|| simple_type("Unit", vec![])));
                    return Some(simple_type("fn", args));
                }
                None
            }
            ExprKind::Field { base, name } => {
                let bt = peel_wrapper_ty(&self.infer_expr_ty(base)?).clone();
                if bt.name == "Pair" && bt.args.len() == 2 {
                    return match name.as_str() {
                        "first" => Some(bt.args[0].clone()),
                        "second" => Some(bt.args[1].clone()),
                        _ => None,
                    };
                }
                self.struct_fields.get(&bt.name).and_then(|fs| fs.get(name)).cloned()
            }
            ExprKind::Index { base, .. } => {
                let bt = peel_wrapper_ty(&self.infer_expr_ty(base)?).clone();
                if matches!(bt.name.as_str(), "Vec" | "Slice") && bt.args.len() == 1 {
                    Some(bt.args[0].clone())
                } else if bt.name == "Bytes" {
                    Some(simple_type("Int", vec![]))
                } else {
                    None
                }
            }
            ExprKind::StructLit { name, fields } => {
                if name == "Pair" && fields.len() == 2 {
                    let f0 = fields.iter().find(|(k, _)| k == "first").and_then(|(_, fe)| self.infer_expr_ty(fe))?;
                    let f1 = fields.iter().find(|(k, _)| k == "second").and_then(|(_, fe)| self.infer_expr_ty(fe))?;
                    return Some(simple_type("Pair", vec![f0, f1]));
                }
                Some(simple_type(name, vec![]))
            }
            ExprKind::VecLit(args) => {
                let el = args.first().and_then(|a| self.infer_expr_ty(a))?;
                Some(simple_type("Vec", vec![el]))
            }
            ExprKind::Variant { ty, name, args } => {
                if ty.is_empty() || ty == "Option" || ty == "Result" {
                    if name == "Some" && args.len() == 1 {
                        return Some(simple_type("Option", vec![self.infer_expr_ty(&args[0])?]));
                    }
                    if name == "Ok" && args.len() == 1 {
                        let ok = self.infer_expr_ty(&args[0])?;
                        return Some(simple_type("Result", vec![simple_type("_", vec![]), ok]));
                    }
                    if name == "Err" && args.len() == 1 {
                        let er = self.infer_expr_ty(&args[0])?;
                        return Some(simple_type("Result", vec![er, simple_type("_", vec![])]));
                    }
                }
                if ty.is_empty() {
                    for (ename, vs) in self.enum_variants {
                        if vs.contains_key(name) {
                            return Some(simple_type(ename, vec![]));
                        }
                    }
                    None
                } else {
                    Some(simple_type(ty, vec![]))
                }
            }
            ExprKind::Call { name, args, inst } => {
                if name.starts_with("__lam#") {
                    return inst
                        .borrow()
                        .as_ref()
                        .and_then(|v| v.first())
                        .map(|t| subst_type(t, self.env));
                }
                if name == "channel" {
                    return None;
                }
                if name == "clone" || name == "own" {
                    return args.first().and_then(|a| self.infer_expr_ty(a));
                }
                let base_name = name.split('[').next().unwrap_or(name);
                if let Some(f) = self.fn_defs.get(base_name) {
                    let mut ret = f.ret.clone().unwrap_or_else(|| simple_type("Unit", vec![]));
                    let tps = self.fn_tparams.get(base_name).cloned().unwrap_or_default();
                    if !tps.is_empty() {
                        if let Some(targs) = inst.borrow().as_ref() {
                            let map: HashMap<String, Type> = tps
                                .iter()
                                .cloned()
                                .zip(targs.iter().map(|t| subst_type(t, self.env)))
                                .collect();
                            ret = subst_type(&ret, &map);
                        } else {
                            let tp_set: HashSet<String> = tps.iter().cloned().collect();
                            let mut map = HashMap::new();
                            for (p, a) in f.params.iter().zip(args.iter()) {
                                if let Some(at) = self.infer_expr_ty(a) {
                                    unify_type_pattern(&p.ty, &at, &tp_set, &mut map);
                                }
                            }
                            ret = subst_type(&ret, &map);
                        }
                    }
                    return Some(subst_type(&ret, self.env));
                }
                if let Some(ft) = self.locals.get(name) {
                    if ft.name == "fn" && !ft.args.is_empty() {
                        return ft.args.last().cloned();
                    }
                }
                None
            }
            ExprKind::Method { recv, name, .. } if name == "clone" => self.infer_expr_ty(recv),
            ExprKind::If { then, els, .. } => then
                .tail
                .as_deref()
                .and_then(|t| self.infer_expr_ty(t))
                .or_else(|| els.as_ref().and_then(|b| b.tail.as_deref()).and_then(|t| self.infer_expr_ty(t))),
            ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => {
                b.tail.as_deref().and_then(|t| self.infer_expr_ty(t))
            }
            _ => None,
        }
    }

    fn bind_pat(&mut self, pat: &Pat, scrut_ty: Option<&Type>) {
        match pat {
            Pat::Bind(n) => {
                if let Some(t) = scrut_ty {
                    self.locals.insert(n.clone(), t.clone());
                }
            }
            Pat::Variant { ty, name, binds } => {
                let mut payload_tys: Option<Vec<Type>> = None;
                if let Some(st) = scrut_ty.map(peel_wrapper_ty) {
                    if st.name == "Result" && st.args.len() == 2 {
                        if name == "Err" {
                            payload_tys = Some(vec![st.args[0].clone()]);
                        } else if name == "Ok" {
                            payload_tys = Some(vec![st.args[1].clone()]);
                        }
                    } else if st.name == "Option" && st.args.len() == 1 && name == "Some" {
                        payload_tys = Some(vec![st.args[0].clone()]);
                    } else if let Some(vs) = self.enum_variants.get(&st.name) {
                        payload_tys = vs.get(name).cloned();
                    }
                }
                if payload_tys.is_none() && !ty.is_empty() {
                    payload_tys = self.enum_variants.get(ty).and_then(|vs| vs.get(name)).cloned();
                }
                if let Some(pts) = payload_tys {
                    for (b, pt) in binds.iter().zip(pts.into_iter()) {
                        if b != "_" {
                            self.locals.insert(b.clone(), pt);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn rewrite_block(&mut self, b: &mut Block) {
        let saved_len = self.locals.len();
        let mut added: Vec<String> = Vec::new();
        for s in b.stmts.iter_mut() {
            match s {
                Stmt::Let { name, ty, value, .. } | Stmt::Var { name, ty, value, .. } => {
                    if let Some(t) = ty.as_mut() {
                        *t = subst_type(t, self.env);
                    }
                    self.rewrite_expr(value);
                    let inferred = ty.clone().or_else(|| self.infer_expr_ty(value));
                    if let Some(t) = inferred {
                        if !self.locals.contains_key(name) {
                            added.push(name.clone());
                        }
                        self.locals.insert(name.clone(), t);
                    }
                }
                Stmt::LetPair { tx, rx, value, .. } => {
                    self.rewrite_expr(value);
                    if let Some(vt) = self.infer_expr_ty(value) {
                        let inner = peel_wrapper_ty(&vt);
                        if matches!(inner.name.as_str(), "Channel" | "WatchPair" | "OneshotPair" | "BroadcastPair") && inner.args.len() == 1 {
                            let el = inner.args[0].clone();
                            if tx != "_" {
                                if !self.locals.contains_key(tx) { added.push(tx.clone()); }
                                self.locals.insert(tx.clone(), simple_type("Sender", vec![el.clone()]));
                            }
                            if rx != "_" {
                                if !self.locals.contains_key(rx) { added.push(rx.clone()); }
                                self.locals.insert(rx.clone(), simple_type("Receiver", vec![el]));
                            }
                        }
                    }
                }
                Stmt::LetFields { ty, fields, value, .. } => {
                    self.rewrite_expr(value);
                    if let Some(fs) = self.struct_fields.get(ty) {
                        for fld in fields {
                            if let Some(ft) = fs.get(fld) {
                                if !self.locals.contains_key(fld) { added.push(fld.clone()); }
                                self.locals.insert(fld.clone(), ft.clone());
                            }
                        }
                    }
                }
                Stmt::Assign { value, .. }
                | Stmt::SetVar { value, .. }
                | Stmt::Expr(value)
                | Stmt::Discard(value)
                | Stmt::Return(value, _) => self.rewrite_expr(value),
                Stmt::IndexAssign { index, value, .. } => {
                    self.rewrite_expr(index);
                    self.rewrite_expr(value);
                }
                Stmt::While { cond, body, .. } => {
                    self.rewrite_expr(cond);
                    self.rewrite_block(body);
                }
                Stmt::Break(_) | Stmt::Continue(_) => {}
            }
        }
        if let Some(t) = b.tail.as_mut() {
            self.rewrite_expr(t);
        }
        let _ = saved_len;
        for k in added {
            self.locals.remove(&k);
        }
    }

    fn rewrite_expr(&mut self, e: &mut Expr) {
        // Fold `error_code[E]()`, `error_retryable[E]()`, and `error_personal[E]()` directly to static literals.
        let folded = match &e.kind {
            ExprKind::Call { name, args, inst }
                if args.is_empty()
                    && is_error_meta_intrinsic(name)
                    && !self.user_shadowed.contains(name.as_str()) =>
            {
                inst.borrow().as_ref().and_then(|v| v.first()).and_then(|first| {
                    let concrete = subst_type(first, self.env);
                    let key = norm_error_name(&concrete.name);
                    self.error_meta.get(&key).map(|meta| match name.as_str() {
                        "error_code" => ExprKind::Str(meta.code.clone()),
                        "error_retryable" => ExprKind::Bool(meta.retryable),
                        "error_personal" => ExprKind::Bool(meta.personal),
                        _ => unreachable!(),
                    })
                })
            }
            _ => None,
        };
        if let Some(lit) = folded {
            e.kind = lit;
            return;
        }
        match &e.kind {
            ExprKind::Method { site, .. } => {
                if let Some(resolved) = Self::resolve_site(site, self.env) {
                    if let ExprKind::Method { recv, args, .. } = std::mem::replace(&mut e.kind, ExprKind::Bool(false)) {
                        let mut all = vec![*recv];
                        all.extend(args);
                        e.kind = ExprKind::Call { name: resolved, args: all, inst: inst_site() };
                    }
                }
            }
            ExprKind::StaticCall { site, .. } => {
                if let Some(resolved) = Self::resolve_site(site, self.env) {
                    if let ExprKind::StaticCall { args, .. } = std::mem::replace(&mut e.kind, ExprKind::Bool(false)) {
                        e.kind = ExprKind::Call { name: resolved, args, inst: inst_site() };
                    }
                }
            }
            _ => {}
        }
        match &mut e.kind {
            ExprKind::Call { name, args, inst } if name == "convert" => {
                for a in args.iter_mut() {
                    self.rewrite_expr(a);
                }
                let meta = inst.borrow().clone();
                if let Some(v) = meta {
                    if let Some(first) = v.first() {
                        if first.name == "__defer_convert" && first.args.len() == 2 {
                            let cf = subst_type(&first.args[0], self.env);
                            let ct = subst_type(&first.args[1], self.env);
                            if let (Some(fk), Some(tk)) = (conv_key_mono(&cf), conv_key_mono(&ct)) {
                                if let Some(conv_fn) = self.converts.get(&(fk, tk)) {
                                    *name = conv_fn.clone();
                                    *inst.borrow_mut() = None;
                                }
                            }
                        } else {
                            *name = first.name.clone();
                            *inst.borrow_mut() = None;
                        }
                    }
                }
            }
            ExprKind::Call { name, args, inst } if name.starts_with("__lam#") || name.starts_with("__lam_param#") => {
                if let Some(targs) = inst.borrow_mut().as_mut() {
                    for t in targs.iter_mut() {
                        *t = subst_type(t, self.env);
                    }
                }
                for a in args {
                    self.rewrite_expr(a);
                }
            }
            ExprKind::Call { name, args, inst } => {
                for a in args.iter_mut() {
                    self.rewrite_expr(a);
                }
                let targs = inst.borrow().clone();
                if let Some(targs) = targs {
                    let concrete: Vec<Type> = targs.iter().map(|t| subst_type(t, self.env)).collect();
                    self.requests.push((name.clone(), concrete.clone()));
                    *name = instance_name(name, &concrete);
                }
            }
            ExprKind::Spawn { name, args } => {
                for a in args.iter_mut() {
                    self.rewrite_expr(a);
                }
                if let (Some(f), Some(tps)) = (self.fn_defs.get(name.as_str()), self.fn_tparams.get(name.as_str())) {
                    if !tps.is_empty() {
                        let tp_set: HashSet<String> = tps.iter().cloned().collect();
                        let mut bindings: HashMap<String, Type> = HashMap::new();
                        for (p, a) in f.params.iter().zip(args.iter()) {
                            if let Some(at) = self.infer_expr_ty(a) {
                                unify_type_pattern(&p.ty, &at, &tp_set, &mut bindings);
                            }
                        }
                        if tps.iter().all(|tp| bindings.contains_key(tp)) {
                            let concrete: Vec<Type> = tps.iter().map(|tp| subst_type(&bindings[tp], self.env)).collect();
                            self.requests.push((name.clone(), concrete.clone()));
                            *name = instance_name(name, &concrete);
                            self.rewritten_spawns += 1;
                        }
                    }
                }
            }
            ExprKind::Decode { target, arg } => {
                *target = subst_type(target, self.env);
                self.rewrite_expr(arg);
            }
            ExprKind::Method { recv, args, .. } => {
                self.rewrite_expr(recv);
                for a in args {
                    self.rewrite_expr(a);
                }
            }
            ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } | ExprKind::VecLit(args) => {
                for a in args {
                    self.rewrite_expr(a);
                }
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                self.rewrite_expr(lhs);
                self.rewrite_expr(rhs);
            }
            ExprKind::Neg(x, _)
            | ExprKind::Not(x)
            | ExprKind::BitNot(x, _)
            | ExprKind::Try(x, _)
            | ExprKind::Field { base: x, .. } => self.rewrite_expr(x),
            ExprKind::Index { base, index } => {
                self.rewrite_expr(base);
                self.rewrite_expr(index);
            }
            ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => {
                for (_, fe) in fields {
                    self.rewrite_expr(fe);
                }
            }
            ExprKind::If { cond, then, els } => {
                self.rewrite_expr(cond);
                self.rewrite_block(then);
                if let Some(el) = els {
                    self.rewrite_block(el);
                }
            }
            ExprKind::Match { scrut, arms } => {
                self.rewrite_expr(scrut);
                let scrut_ty = self.infer_expr_ty(scrut);
                for arm in arms {
                    let prev_locals = self.locals.clone();
                    self.bind_pat(&arm.pat, scrut_ty.as_ref());
                    self.rewrite_expr(&mut arm.body);
                    self.locals = prev_locals;
                }
            }
            ExprKind::Select { arms, .. } => {
                for arm in arms {
                    match &mut arm.kind {
                        crate::parser::SelectArmKind::Recv { chan, .. }
                        | crate::parser::SelectArmKind::CtxDone { ctx: chan, .. }
                        | crate::parser::SelectArmKind::After(chan) => self.rewrite_expr(chan),
                        crate::parser::SelectArmKind::Send { chan, val } => {
                            self.rewrite_expr(chan);
                            self.rewrite_expr(val);
                        }
                        crate::parser::SelectArmKind::Default => {}
                    }
                    self.rewrite_expr(&mut arm.body);
                }
            }
            ExprKind::Block(b) | ExprKind::TryBlock(b) => self.rewrite_block(b),
            ExprKind::Arena { budget, block, .. } => {
                if let Some(b) = budget {
                    self.rewrite_expr(b);
                }
                self.rewrite_block(block);
            }
            ExprKind::With { value, body, .. } => {
                self.rewrite_expr(value);
                self.rewrite_block(body);
            }
            ExprKind::Is { scrut, pat, .. } => {
                self.rewrite_expr(scrut);
                if matches!(pat, Pat::Variant { binds, .. } if binds.iter().any(|n| crate::patlower::inspection(n))) {
                    let ty = self.infer_expr_ty(scrut);
                    self.bind_pat(pat, ty.as_ref());
                    if let (ExprKind::Var(_), Some(t)) = (&scrut.kind, ty) {
                        if t.name != "borrow" && !t.args.iter().any(|a| a.name == "_") {
                            let args = vec![peel_wrapper_ty(&t).clone()];
                            let name = instance_name(PATTERN_READ, &args);
                            self.requests.push((PATTERN_READ.into(), args));
                            let read = ExprKind::Call { name, args: vec![(**scrut).clone()], inst: inst_site() };
                            scrut.kind = read;
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// Rewrites a body under `env` and returns `(requests, rewritten_spawns)`.
#[allow(clippy::too_many_arguments)]
fn rewrite_body(
    f_params: &[Param],
    b: &mut Block,
    env: &HashMap<String, Type>,
    error_meta: &HashMap<String, ErrorMeta>,
    user_shadowed: &HashSet<String>,
    fn_defs: &HashMap<String, FnDef>,
    fn_tparams: &HashMap<String, Vec<String>>,
    converts: &HashMap<(String, String), String>,
    struct_fields: &HashMap<String, HashMap<String, Type>>,
    enum_variants: &HashMap<String, HashMap<String, Vec<Type>>>,
) -> (Vec<(String, Vec<Type>)>, usize) {
    let mut locals = HashMap::new();
    for p in f_params {
        locals.insert(p.name.clone(), subst_type(&p.ty, env));
    }
    let mut r = Rewrite {
        env,
        error_meta,
        user_shadowed,
        fn_defs,
        fn_tparams,
        converts,
        struct_fields,
        enum_variants,
        locals,
        requests: Vec::new(),
        rewritten_spawns: 0,
    };
    r.rewrite_block(b);
    (r.requests, r.rewritten_spawns)
}

/// Records each requested instance that is new, in the order it is first asked for.
fn ask(reqs: Vec<(String, Vec<Type>)>, instances: &mut BTreeMap<String, (String, Vec<Type>)>, queue: &mut VecDeque<String>) {
    for (g, targs) in reqs {
        let iname = instance_name(&g, &targs);
        if !instances.contains_key(&iname) {
            instances.insert(iname.clone(), (g, targs));
            queue.push_back(iname);
        }
    }
}

fn is_fn_type(t: &Type) -> bool {
    t.name == "fn" && !t.args.is_empty()
}

fn type_mentions_non_fn_name(t: &Type, name: &str) -> bool {
    if t.name == "fn" {
        return t.args.iter().any(|a| type_mentions_non_fn_name(a, name));
    }
    if t.name == name && t.args.is_empty() {
        return true;
    }
    t.args.iter().any(|a| type_mentions_non_fn_name(a, name))
}

fn collect_fn_type_effects_mono(t: &Type, out: &mut HashSet<String>) {
    for eff in crate::parser::fn_type_effects(t) {
        out.insert(eff);
    }
    for a in &t.args {
        collect_fn_type_effects_mono(a, out);
    }
}

fn fn_eff_vars_mono(f: &FnDef) -> HashSet<String> {
    let mut mentioned = HashSet::new();
    for e in f.effects.as_deref().unwrap_or(&[]) {
        mentioned.insert(e.clone());
    }
    for p in &f.params {
        collect_fn_type_effects_mono(&p.ty, &mut mentioned);
    }
    if let Some(r) = &f.ret {
        collect_fn_type_effects_mono(r, &mut mentioned);
    }
    let mut out = HashSet::new();
    for tp in &f.tparams {
        if !mentioned.contains(&tp.name) {
            continue;
        }
        let used_as_value_ty = f.params.iter().any(|p| type_mentions_non_fn_name(&p.ty, &tp.name))
            || f.ret.as_ref().is_some_and(|r| type_mentions_non_fn_name(r, &tp.name));
        if !used_as_value_ty {
            out.insert(tp.name.clone());
        }
    }
    out
}

fn type_has_fn_ty(t: &Type) -> bool {
    t.name == "fn" || t.args.iter().any(type_has_fn_ty)
}

fn has_lambdas_or_hofs(prog: &Program) -> bool {
    fn block_has_lam(b: &Block, fn_names: &HashSet<&str>) -> bool {
        b.stmts.iter().any(|s| match s {
            Stmt::Let { ty, value, .. } | Stmt::Var { ty, value, .. } => {
                ty.as_ref().is_some_and(type_has_fn_ty) || expr_has_lam(value, fn_names)
            }
            Stmt::LetPair { value, .. }
            | Stmt::LetFields { value, .. }
            | Stmt::Assign { value, .. }
            | Stmt::SetVar { value, .. }
            | Stmt::Expr(value)
            | Stmt::Discard(value)
            | Stmt::Return(value, _) => expr_has_lam(value, fn_names),
            Stmt::IndexAssign { index, value, .. } => expr_has_lam(index, fn_names) || expr_has_lam(value, fn_names),
            Stmt::While { cond, body, .. } => expr_has_lam(cond, fn_names) || block_has_lam(body, fn_names),
            Stmt::Break(_) | Stmt::Continue(_) => false,
        }) || b.tail.as_deref().is_some_and(|t| expr_has_lam(t, fn_names))
    }
    fn expr_has_lam(e: &Expr, fn_names: &HashSet<&str>) -> bool {
        match &e.kind {
            ExprKind::Var(n) => fn_names.contains(n.as_str()),
            ExprKind::Call { name, args, .. } => name.starts_with("__lam#") || args.iter().any(|a| expr_has_lam(a, fn_names)),
            ExprKind::Spawn { args, .. } | ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } | ExprKind::VecLit(args) => {
                args.iter().any(|a| expr_has_lam(a, fn_names))
            }
            ExprKind::Method { recv, args, .. } => expr_has_lam(recv, fn_names) || args.iter().any(|a| expr_has_lam(a, fn_names)),
            ExprKind::Binary { lhs, rhs, .. } => expr_has_lam(lhs, fn_names) || expr_has_lam(rhs, fn_names),
            ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _) | ExprKind::Field { base: x, .. } | ExprKind::Decode { arg: x, .. } | ExprKind::Is { scrut: x, .. } => expr_has_lam(x, fn_names),
            ExprKind::Index { base, index } => expr_has_lam(base, fn_names) || expr_has_lam(index, fn_names),
            ExprKind::StructLit { fields, .. } => fields.iter().any(|(_, fe)| expr_has_lam(fe, fn_names)),
            ExprKind::If { cond, then, els } => expr_has_lam(cond, fn_names) || block_has_lam(then, fn_names) || els.as_ref().is_some_and(|b| block_has_lam(b, fn_names)),
            ExprKind::Match { scrut, arms } => expr_has_lam(scrut, fn_names) || arms.iter().any(|a| expr_has_lam(&a.body, fn_names)),
            ExprKind::Select { arms, .. } => arms.iter().any(|a| expr_has_lam(&a.body, fn_names)),
            ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => block_has_lam(b, fn_names),
            ExprKind::With { value, body, .. } => expr_has_lam(value, fn_names) || block_has_lam(body, fn_names),
            _ => false,
        }
    }
    let fn_names: HashSet<&str> = prog.fns.iter().map(|f| f.name.as_str()).collect();
    prog.structs.iter().any(|s| s.fields.iter().any(|(_, t)| type_has_fn_ty(t)))
        || prog.enums.iter().any(|e| e.variants.iter().any(|(_, ts)| ts.iter().any(type_has_fn_ty)))
        || prog.fns.iter().any(|f| {
            f.params.iter().any(|p| type_has_fn_ty(&p.ty))
                || f.ret.as_ref().is_some_and(type_has_fn_ty)
                || !fn_eff_vars_mono(f).is_empty()
                || block_has_lam(&f.body, &fn_names)
        })
        || prog.tests.iter().any(|t| block_has_lam(&t.body, &fn_names))
}

/// Inlines `templower`-hoisted `let tmp#N = __lam#...;` bindings back into their call sites.
fn inline_tmp_lambdas(prog: &mut Program) {
    fn is_lam_call(e: &Expr) -> bool {
        matches!(&e.kind, ExprKind::Call { name, .. } if name.starts_with("__lam#"))
    }
    fn subst_expr(
        e: &mut Expr,
        local_hoisted: &mut HashMap<String, Expr>,
        outer_hoisted: &mut HashMap<String, Expr>,
    ) {
        match &mut e.kind {
            ExprKind::Var(n) => {
                if let Some(lam) = local_hoisted.remove(n).or_else(|| outer_hoisted.remove(n)) {
                    *e = lam;
                }
            }
            ExprKind::Call { args, .. } | ExprKind::Spawn { args, .. } | ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } | ExprKind::VecLit(args) => {
                for a in args {
                    subst_expr(a, local_hoisted, outer_hoisted);
                }
            }
            ExprKind::Method { recv, args, .. } => {
                subst_expr(recv, local_hoisted, outer_hoisted);
                for a in args {
                    subst_expr(a, local_hoisted, outer_hoisted);
                }
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                subst_expr(lhs, local_hoisted, outer_hoisted);
                subst_expr(rhs, local_hoisted, outer_hoisted);
            }
            ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _) | ExprKind::Field { base: x, .. } | ExprKind::Decode { arg: x, .. } | ExprKind::Is { scrut: x, .. } => {
                subst_expr(x, local_hoisted, outer_hoisted);
            }
            ExprKind::Index { base, index } => {
                subst_expr(base, local_hoisted, outer_hoisted);
                subst_expr(index, local_hoisted, outer_hoisted);
            }
            ExprKind::StructLit { fields, .. } => {
                for (_, fe) in fields {
                    subst_expr(fe, local_hoisted, outer_hoisted);
                }
            }
            ExprKind::If { cond, then, els } => {
                subst_expr(cond, local_hoisted, outer_hoisted);
                subst_block(then, local_hoisted, outer_hoisted);
                if let Some(el) = els {
                    subst_block(el, local_hoisted, outer_hoisted);
                }
            }
            ExprKind::Match { scrut, arms } => {
                subst_expr(scrut, local_hoisted, outer_hoisted);
                for arm in arms {
                    subst_expr(&mut arm.body, local_hoisted, outer_hoisted);
                }
            }
            ExprKind::Select { arms, .. } => {
                for arm in arms {
                    match &mut arm.kind {
                        crate::parser::SelectArmKind::Recv { chan, .. }
                        | crate::parser::SelectArmKind::CtxDone { ctx: chan, .. }
                        | crate::parser::SelectArmKind::After(chan) => subst_expr(chan, local_hoisted, outer_hoisted),
                        crate::parser::SelectArmKind::Send { chan, val } => {
                            subst_expr(chan, local_hoisted, outer_hoisted);
                            subst_expr(val, local_hoisted, outer_hoisted);
                        }
                        crate::parser::SelectArmKind::Default => {}
                    }
                    subst_expr(&mut arm.body, local_hoisted, outer_hoisted);
                }
            }
            ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => {
                subst_block(b, local_hoisted, outer_hoisted);
            }
            ExprKind::With { value, body, .. } => {
                subst_expr(value, local_hoisted, outer_hoisted);
                subst_block(body, local_hoisted, outer_hoisted);
            }
            _ => {}
        }
    }
    fn subst_block(
        b: &mut Block,
        mid_hoisted: &mut HashMap<String, Expr>,
        outer_hoisted: &mut HashMap<String, Expr>,
    ) {
        let mut local_hoisted = HashMap::new();
        let stmts = std::mem::take(&mut b.stmts);
        let mut out_stmts = Vec::with_capacity(stmts.len());
        for mut s in stmts {
            let mut keep = true;
            match &mut s {
                Stmt::Let { name, value, .. } => {
                    subst_expr(value, &mut local_hoisted, mid_hoisted);
                    if !outer_hoisted.is_empty() {
                        let mut empty = HashMap::new();
                        subst_expr(value, &mut empty, outer_hoisted);
                    }
                    if name.starts_with("tmp#") && is_lam_call(value) {
                        local_hoisted.insert(name.clone(), value.clone());
                        keep = false;
                    }
                }
                Stmt::LetPair { value, .. }
                | Stmt::Var { value, .. }
                | Stmt::LetFields { value, .. }
                | Stmt::Assign { value, .. }
                | Stmt::SetVar { value, .. }
                | Stmt::Expr(value)
                | Stmt::Discard(value)
                | Stmt::Return(value, _) => {
                    subst_expr(value, &mut local_hoisted, mid_hoisted);
                    if !outer_hoisted.is_empty() {
                        let mut empty = HashMap::new();
                        subst_expr(value, &mut empty, outer_hoisted);
                    }
                }
                Stmt::IndexAssign { index, value, .. } => {
                    subst_expr(index, &mut local_hoisted, mid_hoisted);
                    subst_expr(value, &mut local_hoisted, mid_hoisted);
                    if !outer_hoisted.is_empty() {
                        let mut empty = HashMap::new();
                        subst_expr(index, &mut empty, outer_hoisted);
                        subst_expr(value, &mut empty, outer_hoisted);
                    }
                }
                Stmt::While { cond, body, .. } => {
                    subst_expr(cond, &mut local_hoisted, mid_hoisted);
                    if !outer_hoisted.is_empty() {
                        let mut empty = HashMap::new();
                        subst_expr(cond, &mut empty, outer_hoisted);
                    }
                    subst_block(body, &mut local_hoisted, mid_hoisted);
                }
                Stmt::Break(_) | Stmt::Continue(_) => {}
            }
            if keep {
                out_stmts.push(s);
            }
        }
        b.stmts = out_stmts;
        if let Some(t) = b.tail.as_mut() {
            subst_expr(t, &mut local_hoisted, mid_hoisted);
            if !outer_hoisted.is_empty() {
                let mut empty = HashMap::new();
                subst_expr(t, &mut empty, outer_hoisted);
            }
        }
        for (k, v) in local_hoisted {
            b.stmts.push(Stmt::Let {
                name: k,
                ty: None,
                value: v,
                line: 0,
            });
        }
    }
    let mut empty1 = HashMap::new();
    let mut empty2 = HashMap::new();
    for f in prog.fns.iter_mut() {
        subst_block(&mut f.body, &mut empty1, &mut empty2);
    }
    for t in prog.tests.iter_mut() {
        subst_block(&mut t.body, &mut empty1, &mut empty2);
    }
}

#[derive(Debug, Clone)]
struct LamCaptureMeta {
    name: String,
    param_ty: Type,
    is_borrow: bool,
    is_move: bool,
}

fn lift_lambdas_in_prog(
    prog: &mut Program,
    lam_metas: &mut HashMap<String, Vec<LamCaptureMeta>>,
) -> usize {
    struct Lifter<'a> {
        owner: &'a str,
        owner_pkg: &'a str,
        next_idx: usize,
        lifted: Vec<FnDef>,
        lam_metas: &'a mut HashMap<String, Vec<LamCaptureMeta>>,
    }
    impl Lifter<'_> {
        fn block(&mut self, b: &mut Block) {
            for s in b.stmts.iter_mut() {
                match s {
                    Stmt::Let { value, .. }
                    | Stmt::LetPair { value, .. }
                    | Stmt::Var { value, .. }
                    | Stmt::LetFields { value, .. }
                    | Stmt::Assign { value, .. }
                    | Stmt::SetVar { value, .. }
                    | Stmt::Expr(value)
                    | Stmt::Discard(value)
                    | Stmt::Return(value, _) => self.expr(value),
                    Stmt::IndexAssign { index, value, .. } => {
                        self.expr(index);
                        self.expr(value);
                    }
                    Stmt::While { cond, body, .. } => {
                        self.expr(cond);
                        self.block(body);
                    }
                    Stmt::Break(_) | Stmt::Continue(_) => {}
                }
            }
            if let Some(t) = b.tail.as_mut() {
                self.expr(t);
            }
        }
        fn expr(&mut self, e: &mut Expr) {
            match &mut e.kind {
                ExprKind::Call { name, args, inst } if name.starts_with("__lam#") => {
                    let line = e.line;
                    if let Some(Expr { kind: ExprKind::Block(b), .. }) = args.first_mut() {
                        self.block(b);
                    }
                    let meta = inst.borrow().clone().unwrap_or_default();
                    let fn_ast = meta.first().cloned().unwrap_or(Type {
                        name: "fn".to_string(),
                        args: vec![Type { name: "Unit".to_string(), args: vec![], source: None, region: None }],
                        source: None,
                        region: None,
                    });
                    let has_try = meta.get(1).is_some_and(|t| t.name == "__lam_try");
                    let mut captures = Vec::new();
                    for cap in meta.iter().skip(2) {
                        if let Some(param_ty) = cap.args.first().cloned() {
                            let is_borrow = cap.source.as_deref() == Some("borrow") || param_ty.name == "borrow";
                            let is_move = cap.source.as_deref() == Some("move");
                            captures.push(LamCaptureMeta {
                                name: cap.name.clone(),
                                param_ty,
                                is_borrow,
                                is_move,
                            });
                        }
                    }
                    let (fn_param_tys, fn_ret_ty) = if fn_ast.name == "fn" && !fn_ast.args.is_empty() {
                        let (ps, r) = fn_ast.args.split_at(fn_ast.args.len() - 1);
                        (ps.to_vec(), r[0].clone())
                    } else {
                        (Vec::new(), Type { name: "Unit".to_string(), args: vec![], source: None, region: None })
                    };
                    let ExprKind::Call { args: mut call_args, .. } =
                        std::mem::replace(&mut e.kind, ExprKind::Bool(false))
                    else {
                        return;
                    };
                    let inner_block = match call_args.pop() {
                        Some(Expr { kind: ExprKind::Block(b), .. }) => b,
                        _ => Block { stmts: Vec::new(), tail: None },
                    };
                    let mut lam_param_names = Vec::new();
                    let mut body_stmts = Vec::new();
                    for s in inner_block.stmts {
                        if let Stmt::Let {
                            name: pname,
                            value: Expr { kind: ExprKind::Call { name: pn, .. }, .. },
                            ..
                        } = &s
                        {
                            if pn.starts_with("__lam_param#") {
                                lam_param_names.push(pname.clone());
                                continue;
                            }
                        }
                        body_stmts.push(s);
                    }
                    let lam_name = format!("{}$lam{}", self.owner, self.next_idx);
                    self.next_idx += 1;
                    let mut params: Vec<Param> = lam_param_names
                        .iter()
                        .enumerate()
                        .map(|(i, pname)| {
                            let pty = fn_param_tys.get(i).cloned().unwrap_or(Type {
                                name: "Int".to_string(),
                                args: vec![],
                                source: None,
                                region: None,
                            });
                            Param {
                                name: pname.clone(),
                                read: pty.name == "borrow",
                                ty: pty,
                            }
                        })
                        .collect();
                    let mut cap_args = Vec::new();
                    for cap in &captures {
                        params.push(Param {
                            name: cap.name.clone(),
                            ty: cap.param_ty.clone(),
                            read: cap.is_borrow,
                        });
                        cap_args.push(Expr {
                            line,
                            kind: ExprKind::Var(cap.name.clone()),
                        });
                    }
                    let body_block = Block {
                        stmts: body_stmts,
                        tail: inner_block.tail,
                    };
                    let final_body = if has_try {
                        Block {
                            stmts: Vec::new(),
                            tail: Some(Box::new(Expr {
                                line,
                                kind: ExprKind::TryBlock(body_block),
                            })),
                        }
                    } else {
                        body_block
                    };
                    self.lam_metas.insert(lam_name.clone(), captures);
                    self.lifted.push(FnDef {
                        name: lam_name.clone(),
                        is_pub: false,
                        idempotent: false,
                        impl_method: false,
                        bodyless: false,
                        nocancel: false,
                        pkg: self.owner_pkg.to_string(),
                        tparams: Vec::new(),
                        params,
                        ret: Some(fn_ret_ty),
                        infer_ret: false,
                        effects: None,
                        read_default: false,
                        attrs: Vec::new(),
                        body: final_body,
                        line,
                    });
                    e.kind = ExprKind::Call {
                        name: format!("__callable#{}", lam_name),
                        args: cap_args,
                        inst: inst_site(),
                    };
                }
                ExprKind::Call { args, .. }
                | ExprKind::Spawn { args, .. }
                | ExprKind::Variant { args, .. }
                | ExprKind::StaticCall { args, .. }
                | ExprKind::VecLit(args) => {
                    for a in args {
                        self.expr(a);
                    }
                }
                ExprKind::Method { recv, args, .. } => {
                    self.expr(recv);
                    for a in args {
                        self.expr(a);
                    }
                }
                ExprKind::Binary { lhs, rhs, .. } => {
                    self.expr(lhs);
                    self.expr(rhs);
                }
                ExprKind::Neg(x, _)
                | ExprKind::Not(x)
                | ExprKind::BitNot(x, _)
                | ExprKind::Try(x, _)
                | ExprKind::Field { base: x, .. } => self.expr(x),
                ExprKind::Index { base, index } => {
                    self.expr(base);
                    self.expr(index);
                }
                ExprKind::StructLit { fields, .. } => {
                    for (_, fe) in fields {
                        self.expr(fe);
                    }
                }
                ExprKind::If { cond, then, els } => {
                    self.expr(cond);
                    self.block(then);
                    if let Some(el) = els {
                        self.block(el);
                    }
                }
                ExprKind::Match { scrut, arms } => {
                    self.expr(scrut);
                    for arm in arms {
                        self.expr(&mut arm.body);
                    }
                }
                ExprKind::Select { arms, .. } => {
                    for arm in arms {
                        match &mut arm.kind {
                            crate::parser::SelectArmKind::Recv { chan, .. }
                            | crate::parser::SelectArmKind::CtxDone { ctx: chan, .. }
                            | crate::parser::SelectArmKind::After(chan) => self.expr(chan),
                            crate::parser::SelectArmKind::Send { chan, val } => {
                                self.expr(chan);
                                self.expr(val);
                            }
                            crate::parser::SelectArmKind::Default => {}
                        }
                        self.expr(&mut arm.body);
                    }
                }
                ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => self.block(b),
                ExprKind::With { value, body, .. } => {
                    self.expr(value);
                    self.block(body);
                }
                ExprKind::Is { scrut, .. } => self.expr(scrut),
                _ => {}
            }
        }
    }
    let mut all_lifted = Vec::new();
    for f in prog.fns.iter_mut() {
        let mut lifter = Lifter {
            owner: &f.name,
            owner_pkg: &f.pkg,
            next_idx: 0,
            lifted: Vec::new(),
            lam_metas,
        };
        lifter.block(&mut f.body);
        all_lifted.extend(lifter.lifted);
    }
    for t in prog.tests.iter_mut() {
        let owner = format!("test#{}", t.line);
        let mut lifter = Lifter {
            owner: &owner,
            owner_pkg: "",
            next_idx: 0,
            lifted: Vec::new(),
            lam_metas,
        };
        lifter.block(&mut t.body);
        all_lifted.extend(lifter.lifted);
    }
    let count = all_lifted.len();
    prog.fns.extend(all_lifted);
    count
}

fn collect_direct_effects(
    prog: &Program,
    base_inferred: &BTreeMap<String, Vec<String>>,
    hof_eff_vars: &HashMap<String, HashSet<String>>,
) -> HashMap<String, Vec<String>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for f in &prog.fns {
        if let Some(es) = &f.effects {
            out.insert(f.name.clone(), es.clone());
        } else if let Some(es) = base_inferred.get(&f.name) {
            out.insert(f.name.clone(), es.clone());
        }
    }
    fn walk_block(
        b: &Block,
        eff_map: &HashMap<String, Vec<String>>,
        hof_eff_vars: &HashMap<String, HashSet<String>>,
        acc: &mut BTreeSet<String>,
    ) {
        for s in &b.stmts {
            match s {
                Stmt::Let { value, .. }
                | Stmt::LetPair { value, .. }
                | Stmt::Var { value, .. }
                | Stmt::LetFields { value, .. }
                | Stmt::Assign { value, .. }
                | Stmt::SetVar { value, .. }
                | Stmt::Expr(value)
                | Stmt::Discard(value)
                | Stmt::Return(value, _) => walk_expr(value, eff_map, hof_eff_vars, acc),
                Stmt::IndexAssign { index, value, .. } => {
                    walk_expr(index, eff_map, hof_eff_vars, acc);
                    walk_expr(value, eff_map, hof_eff_vars, acc);
                }
                Stmt::While { cond, body, .. } => {
                    walk_expr(cond, eff_map, hof_eff_vars, acc);
                    walk_block(body, eff_map, hof_eff_vars, acc);
                }
                Stmt::Break(_) | Stmt::Continue(_) => {}
            }
        }
        if let Some(t) = &b.tail {
            walk_expr(t, eff_map, hof_eff_vars, acc);
        }
    }
    fn walk_expr(
        e: &Expr,
        eff_map: &HashMap<String, Vec<String>>,
        hof_eff_vars: &HashMap<String, HashSet<String>>,
        acc: &mut BTreeSet<String>,
    ) {
        match &e.kind {
            ExprKind::Call { name, args, .. } => {
                if let Some(bes) = crate::checker::builtin_effects(name) {
                    for b in bes {
                        acc.insert((*b).to_string());
                    }
                } else if let Some(fes) = eff_map.get(name) {
                    let evs = hof_eff_vars.get(name);
                    for fe in fes {
                        if !evs.is_some_and(|vs| vs.contains(fe)) {
                            acc.insert(fe.clone());
                        }
                    }
                }
                if hof_eff_vars.contains_key(name) {
                    for a in args {
                        if let ExprKind::Var(an) = &a.kind {
                            if let Some(aes) = eff_map.get(an) {
                                let aevs = hof_eff_vars.get(an);
                                for ae in aes {
                                    if !aevs.is_some_and(|vs| vs.contains(ae)) {
                                        acc.insert(ae.clone());
                                    }
                                }
                            }
                        }
                    }
                }
                for a in args {
                    walk_expr(a, eff_map, hof_eff_vars, acc);
                }
            }
            ExprKind::Spawn { args, .. } => {
                acc.insert("Spawn".to_string());
                for a in args {
                    walk_expr(a, eff_map, hof_eff_vars, acc);
                }
            }
            ExprKind::Select { arms, .. } => {
                if !arms.iter().any(|a| matches!(a.kind, crate::parser::SelectArmKind::Default)) {
                    acc.insert("Suspend".to_string());
                }
                if arms.iter().any(|a| {
                    matches!(
                        a.kind,
                        crate::parser::SelectArmKind::After(_)
                            | crate::parser::SelectArmKind::CtxDone { .. }
                    )
                }) {
                    acc.insert("Clock".to_string());
                }
                for arm in arms {
                    match &arm.kind {
                        crate::parser::SelectArmKind::Recv { chan, .. }
                        | crate::parser::SelectArmKind::CtxDone { ctx: chan, .. }
                        | crate::parser::SelectArmKind::After(chan) => walk_expr(chan, eff_map, hof_eff_vars, acc),
                        crate::parser::SelectArmKind::Send { chan, val } => {
                            walk_expr(chan, eff_map, hof_eff_vars, acc);
                            walk_expr(val, eff_map, hof_eff_vars, acc);
                        }
                        crate::parser::SelectArmKind::Default => {}
                    }
                    walk_expr(&arm.body, eff_map, hof_eff_vars, acc);
                }
            }
            ExprKind::Method { recv, name, args, .. } => {
                if matches!(name.as_str(), "recv_where" | "select") {
                    acc.insert("Suspend".to_string());
                }
                walk_expr(recv, eff_map, hof_eff_vars, acc);
                for a in args {
                    walk_expr(a, eff_map, hof_eff_vars, acc);
                }
            }
            ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } | ExprKind::VecLit(args) => {
                for a in args {
                    walk_expr(a, eff_map, hof_eff_vars, acc);
                }
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                walk_expr(lhs, eff_map, hof_eff_vars, acc);
                walk_expr(rhs, eff_map, hof_eff_vars, acc);
            }
            ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _) | ExprKind::Field { base: x, .. } => walk_expr(x, eff_map, hof_eff_vars, acc),
            ExprKind::Index { base, index } => {
                walk_expr(base, eff_map, hof_eff_vars, acc);
                walk_expr(index, eff_map, hof_eff_vars, acc);
            }
            ExprKind::StructLit { fields, .. } => {
                for (_, fe) in fields {
                    walk_expr(fe, eff_map, hof_eff_vars, acc);
                }
            }
            ExprKind::If { cond, then, els } => {
                walk_expr(cond, eff_map, hof_eff_vars, acc);
                walk_block(then, eff_map, hof_eff_vars, acc);
                if let Some(el) = els {
                    walk_block(el, eff_map, hof_eff_vars, acc);
                }
            }
            ExprKind::Match { scrut, arms } => {
                walk_expr(scrut, eff_map, hof_eff_vars, acc);
                for arm in arms {
                    walk_expr(&arm.body, eff_map, hof_eff_vars, acc);
                }
            }
            ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => walk_block(b, eff_map, hof_eff_vars, acc),
            ExprKind::With { value, body, .. } => {
                walk_expr(value, eff_map, hof_eff_vars, acc);
                walk_block(body, eff_map, hof_eff_vars, acc);
            }
            ExprKind::Is { scrut, .. } => walk_expr(scrut, eff_map, hof_eff_vars, acc),
            _ => {}
        }
    }
    // Lifted lambdas are ordered inner-before-outer, so a short fixpoint resolves all lifted effects.
    for _ in 0..3 {
        let mut changed = false;
        for f in &prog.fns {
            if f.effects.is_some() || (!f.name.contains("$lam") && base_inferred.contains_key(&f.name)) {
                continue;
            }
            let mut acc: BTreeSet<String> = out.get(&f.name).cloned().unwrap_or_default().into_iter().collect();
            walk_block(&f.body, &out, hof_eff_vars, &mut acc);
            let next: Vec<String> = acc.into_iter().collect();
            if out.get(&f.name) != Some(&next) {
                out.insert(f.name.clone(), next);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    out
}

#[derive(Debug, Clone)]
struct HofCallable {
    target_fn: String,
    cap_params: Vec<LamCaptureMeta>,
    cap_effects: Vec<String>,
}

fn compute_non_escaping_hofs(prog: &Program) -> HashSet<String> {
    let mut non_esc: HashSet<(String, usize)> = HashSet::new();
    for f in &prog.fns {
        for (i, p) in f.params.iter().enumerate() {
            if is_fn_type(&p.ty) {
                non_esc.insert((f.name.clone(), i));
            }
        }
    }
    struct EscCk<'a> {
        pname: &'a str,
        non_esc: &'a HashSet<(String, usize)>,
        escaped: bool,
    }
    impl EscCk<'_> {
        fn expr(&mut self, e: &Expr, in_non_esc_ctx: bool) {
            if self.escaped {
                return;
            }
            match &e.kind {
                ExprKind::Var(n) if n == self.pname => {
                    if !in_non_esc_ctx {
                        self.escaped = true;
                    }
                }
                ExprKind::Call { name, args, .. } if name.starts_with("__lam#") => {
                    if let Some(Expr { kind: ExprKind::Block(b), .. }) = args.first() {
                        self.block(b, in_non_esc_ctx);
                    }
                }
                ExprKind::Call { name, args, .. } => {
                    for (idx, a) in args.iter().enumerate() {
                        let ok = name == self.pname || self.non_esc.contains(&(name.clone(), idx));
                        self.expr(a, ok);
                    }
                }
                ExprKind::Spawn { args, .. }
                | ExprKind::Variant { args, .. }
                | ExprKind::StaticCall { args, .. }
                | ExprKind::VecLit(args) => {
                    for a in args {
                        self.expr(a, false);
                    }
                }
                ExprKind::Method { recv, args, .. } => {
                    self.expr(recv, false);
                    for a in args {
                        self.expr(a, false);
                    }
                }
                ExprKind::Binary { lhs, rhs, .. } => {
                    self.expr(lhs, false);
                    self.expr(rhs, false);
                }
                ExprKind::Neg(x, _)
                | ExprKind::Not(x)
                | ExprKind::BitNot(x, _)
                | ExprKind::Try(x, _)
                | ExprKind::Field { base: x, .. }
                | ExprKind::Decode { arg: x, .. }
                | ExprKind::Is { scrut: x, .. } => self.expr(x, false),
                ExprKind::Index { base, index } => {
                    self.expr(base, false);
                    self.expr(index, false);
                }
                ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => {
                    for (_, fe) in fields {
                        self.expr(fe, false);
                    }
                }
                ExprKind::If { cond, then, els } => {
                    self.expr(cond, false);
                    self.block(then, false);
                    if let Some(el) = els {
                        self.block(el, false);
                    }
                }
                ExprKind::Match { scrut, arms } => {
                    self.expr(scrut, false);
                    for a in arms {
                        self.expr(&a.body, false);
                    }
                }
                ExprKind::Select { arms, .. } => {
                    for a in arms {
                        match &a.kind {
                            crate::parser::SelectArmKind::Recv { chan, .. }
                            | crate::parser::SelectArmKind::CtxDone { ctx: chan, .. }
                            | crate::parser::SelectArmKind::After(chan) => self.expr(chan, false),
                            crate::parser::SelectArmKind::Send { chan, val } => {
                                self.expr(chan, false);
                                self.expr(val, false);
                            }
                            crate::parser::SelectArmKind::Default => {}
                        }
                        self.expr(&a.body, false);
                    }
                }
                ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => self.block(b, false),
                ExprKind::With { value, body, .. } => {
                    self.expr(value, false);
                    self.block(body, false);
                }
                _ => {}
            }
        }
        fn block(&mut self, b: &Block, allow_tail: bool) {
            for s in &b.stmts {
                match s {
                    Stmt::Let { value, .. }
                    | Stmt::LetPair { value, .. }
                    | Stmt::Var { value, .. }
                    | Stmt::LetFields { value, .. }
                    | Stmt::Assign { value, .. }
                    | Stmt::SetVar { value, .. }
                    | Stmt::Expr(value)
                    | Stmt::Discard(value)
                    | Stmt::Return(value, _) => self.expr(value, false),
                    Stmt::IndexAssign { index, value, .. } => {
                        self.expr(index, false);
                        self.expr(value, false);
                    }
                    Stmt::While { cond, body, .. } => {
                        self.expr(cond, false);
                        self.block(body, false);
                    }
                    Stmt::Break(_) | Stmt::Continue(_) => {}
                }
            }
            if let Some(t) = &b.tail {
                self.expr(t, allow_tail);
            }
        }
    }
    loop {
        let mut removed = Vec::new();
        for &(ref fname, idx) in &non_esc {
            if let Some(f) = prog.fns.iter().find(|f| f.name == *fname) {
                if let Some(p) = f.params.get(idx) {
                    let mut ck = EscCk { pname: &p.name, non_esc: &non_esc, escaped: false };
                    ck.block(&f.body, false);
                    if ck.escaped {
                        removed.push((fname.clone(), idx));
                    }
                }
            }
        }
        if removed.is_empty() {
            break;
        }
        for k in removed {
            non_esc.remove(&k);
        }
    }
    let mut out = HashSet::new();
    for f in &prog.fns {
        if f.ret.as_ref().is_some_and(type_has_fn_ty) {
            continue;
        }
        let mut has_fn = false;
        let mut all_non_esc = true;
        for (i, p) in f.params.iter().enumerate() {
            if is_fn_type(&p.ty) {
                has_fn = true;
                if !non_esc.contains(&(f.name.clone(), i)) {
                    all_non_esc = false;
                    break;
                }
            } else if type_has_fn_ty(&p.ty) {
                all_non_esc = false;
                break;
            }
        }
        if has_fn && all_non_esc {
            out.insert(f.name.clone());
        }
    }
    out
}

fn specialize_hofs(
    prog: &mut Program,
    lam_metas: &HashMap<String, Vec<LamCaptureMeta>>,
    fn_effects: &HashMap<String, Vec<String>>,
    hof_eff_vars: &HashMap<String, HashSet<String>>,
) -> BTreeMap<String, usize> {
    let non_esc_hofs = compute_non_escaping_hofs(prog);
    let top_fns: HashSet<String> = prog.fns.iter().map(|f| f.name.clone()).collect();
    let hofs: HashMap<String, FnDef> = prog
        .fns
        .iter()
        .filter(|f| non_esc_hofs.contains(&f.name) && !lam_metas.contains_key(&f.name))
        .map(|f| (f.name.clone(), f.clone()))
        .collect();
    if hofs.is_empty() {
        return BTreeMap::new();
    }

    let mut roots: Vec<FnDef> = prog
        .fns
        .iter()
        .filter(|f| !hofs.contains_key(&f.name))
        .cloned()
        .collect();
    let mut specs: BTreeMap<String, (String, Vec<(usize, HofCallable)>)> = BTreeMap::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    let mut keep_base: HashSet<String> = HashSet::new();

    struct SpecRewriter<'a> {
        hofs: &'a HashMap<String, FnDef>,
        top_fns: &'a HashSet<String>,
        lam_metas: &'a HashMap<String, Vec<LamCaptureMeta>>,
        fn_effects: &'a HashMap<String, Vec<String>>,
        param_env: &'a HashMap<String, (String, Vec<String>, Vec<LamCaptureMeta>, Vec<String>)>,
        local_vars: HashSet<String>,
        specs: &'a mut BTreeMap<String, (String, Vec<(usize, HofCallable)>)>,
        queue: &'a mut VecDeque<String>,
        keep_base: &'a mut HashSet<String>,
    }

    impl SpecRewriter<'_> {
        fn block(&mut self, b: &mut Block) {
            let mut added = Vec::new();
            for s in b.stmts.iter_mut() {
                match s {
                    Stmt::Let { name, value, .. } | Stmt::Var { name, value, .. } => {
                        self.expr(value);
                        if self.local_vars.insert(name.clone()) {
                            added.push(name.clone());
                        }
                    }
                    Stmt::LetPair { tx, rx, value, .. } => {
                        self.expr(value);
                        if tx != "_" && self.local_vars.insert(tx.clone()) { added.push(tx.clone()); }
                        if rx != "_" && self.local_vars.insert(rx.clone()) { added.push(rx.clone()); }
                    }
                    Stmt::LetFields { fields, value, .. } => {
                        self.expr(value);
                        for f in fields {
                            if self.local_vars.insert(f.clone()) { added.push(f.clone()); }
                        }
                    }
                    Stmt::Assign { value, .. }
                    | Stmt::SetVar { value, .. }
                    | Stmt::Expr(value)
                    | Stmt::Discard(value)
                    | Stmt::Return(value, _) => self.expr(value),
                    Stmt::IndexAssign { index, value, .. } => {
                        self.expr(index);
                        self.expr(value);
                    }
                    Stmt::While { cond, body, .. } => {
                        self.expr(cond);
                        self.block(body);
                    }
                    Stmt::Break(_) | Stmt::Continue(_) => {}
                }
            }
            if let Some(t) = b.tail.as_mut() {
                self.expr(t);
            }
            for k in added {
                self.local_vars.remove(&k);
            }
        }

        fn expr(&mut self, e: &mut Expr) {
            match &mut e.kind {
                ExprKind::Call { name, args, .. } if name == "race" || name == "retry" => {
                    for a in args.iter() {
                        if let ExprKind::Var(vn) = &a.kind {
                            if self.hofs.contains_key(vn.as_str()) {
                                self.keep_base.insert(vn.clone());
                            }
                        }
                    }
                }
                ExprKind::Call { name, args, .. } if name.starts_with("__callable#") => {
                    let target = name.trim_start_matches("__callable#").to_string();
                    if self.hofs.contains_key(&target) {
                        self.keep_base.insert(target);
                    }
                    for a in args.iter_mut() {
                        self.expr(a);
                    }
                }
                ExprKind::Call { name, args, .. } => {
                    for a in args.iter_mut() {
                        if let ExprKind::Call { name: cn, .. } = &a.kind {
                            if cn.starts_with("__callable#") {
                                continue;
                            }
                        }
                        self.expr(a);
                    }
                    if let Some((target_fn, extra_caps, _, _)) = self.param_env.get(name.as_str()).cloned() {
                        let line = e.line;
                        for cap_p in extra_caps {
                            args.push(Expr { line, kind: ExprKind::Var(cap_p) });
                        }
                        *name = target_fn;
                        return;
                    }
                    if let Some(hof) = self.hofs.get(name.as_str()) {
                        let all_static = args.iter().enumerate().all(|(i, a)| {
                            if !hof.params.get(i).is_some_and(|p| is_fn_type(&p.ty)) {
                                return true;
                            }
                            match &a.kind {
                                ExprKind::Call { name: cn, .. } if cn.starts_with("__callable#") => true,
                                ExprKind::Var(vn) => {
                                    self.param_env.contains_key(vn)
                                        || (!self.local_vars.contains(vn) && self.top_fns.contains(vn))
                                }
                                _ => false,
                            }
                        });
                        if !all_static {
                            self.keep_base.insert(name.clone());
                            return;
                        }
                        let mut fn_bindings: Vec<(usize, HofCallable)> = Vec::new();
                        let mut new_args: Vec<Expr> = Vec::new();
                        let mut extra_cap_exprs: Vec<Expr> = Vec::new();
                        let orig_args = std::mem::take(args);
                        for (i, arg) in orig_args.into_iter().enumerate() {
                            if hof.params.get(i).is_some_and(|p| is_fn_type(&p.ty)) {
                                match arg.kind {
                                    ExprKind::Call { name: cn, args: cap_exprs, .. } if cn.starts_with("__callable#") => {
                                        let target_fn = cn.trim_start_matches("__callable#").to_string();
                                        let cap_params = self.lam_metas.get(&target_fn).cloned().unwrap_or_default();
                                        let cap_effects = self.fn_effects.get(&target_fn).cloned().unwrap_or_default();
                                        fn_bindings.push((i, HofCallable { target_fn, cap_params, cap_effects }));
                                        extra_cap_exprs.extend(cap_exprs);
                                    }
                                    ExprKind::Var(vn) => {
                                        if let Some((target_fn, extra_caps, cap_params, cap_effects)) = self.param_env.get(&vn).cloned() {
                                            let line = arg.line;
                                            fn_bindings.push((i, HofCallable { target_fn, cap_params, cap_effects }));
                                            for cp in extra_caps {
                                                extra_cap_exprs.push(Expr { line, kind: ExprKind::Var(cp) });
                                            }
                                        } else {
                                            let cap_effects = self.fn_effects.get(&vn).cloned().unwrap_or_default();
                                            fn_bindings.push((
                                                i,
                                                HofCallable {
                                                    target_fn: vn,
                                                    cap_params: Vec::new(),
                                                    cap_effects,
                                                },
                                            ));
                                        }
                                    }
                                    _ => {
                                        new_args.push(arg);
                                    }
                                }
                            } else {
                                new_args.push(arg);
                            }
                        }
                        new_args.extend(extra_cap_exprs);
                        *args = new_args;
                        if !fn_bindings.is_empty() {
                            let key_parts: Vec<String> = fn_bindings.iter().map(|(_, c)| c.target_fn.clone()).collect();
                            let spec_name = format!("{}[{}]", name, key_parts.join(","));
                            if !self.specs.contains_key(&spec_name) {
                                self.specs.insert(spec_name.clone(), (name.clone(), fn_bindings));
                                self.queue.push_back(spec_name.clone());
                            }
                            *name = spec_name;
                        }
                    }
                }
                ExprKind::Spawn { name, args } => {
                    if self.hofs.contains_key(name.as_str()) {
                        self.keep_base.insert(name.clone());
                    }
                    for a in args {
                        self.expr(a);
                    }
                }
                ExprKind::Var(vn) => {
                    if !self.local_vars.contains(vn) && self.hofs.contains_key(vn.as_str()) {
                        self.keep_base.insert(vn.clone());
                    }
                }
                | ExprKind::Variant { args, .. }
                | ExprKind::StaticCall { args, .. }
                | ExprKind::VecLit(args) => {
                    for a in args {
                        self.expr(a);
                    }
                }
                ExprKind::Method { recv, args, .. } => {
                    self.expr(recv);
                    for a in args {
                        self.expr(a);
                    }
                }
                ExprKind::Binary { lhs, rhs, .. } => {
                    self.expr(lhs);
                    self.expr(rhs);
                }
                ExprKind::Neg(x, _)
                | ExprKind::Not(x)
                | ExprKind::BitNot(x, _)
                | ExprKind::Try(x, _)
                | ExprKind::Field { base: x, .. } => self.expr(x),
                ExprKind::Index { base, index } => {
                    self.expr(base);
                    self.expr(index);
                }
                ExprKind::StructLit { fields, .. } => {
                    for (_, fe) in fields {
                        self.expr(fe);
                    }
                }
                ExprKind::If { cond, then, els } => {
                    self.expr(cond);
                    self.block(then);
                    if let Some(el) = els {
                        self.block(el);
                    }
                }
                ExprKind::Match { scrut, arms } => {
                    self.expr(scrut);
                    for arm in arms {
                        self.expr(&mut arm.body);
                    }
                }
                ExprKind::Select { arms, .. } => {
                    for arm in arms {
                        match &mut arm.kind {
                            crate::parser::SelectArmKind::Recv { chan, .. }
                            | crate::parser::SelectArmKind::CtxDone { ctx: chan, .. }
                            | crate::parser::SelectArmKind::After(chan) => self.expr(chan),
                            crate::parser::SelectArmKind::Send { chan, val } => {
                                self.expr(chan);
                                self.expr(val);
                            }
                            crate::parser::SelectArmKind::Default => {}
                        }
                        self.expr(&mut arm.body);
                    }
                }
                ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => self.block(b),
                ExprKind::With { value, body, .. } => {
                    self.expr(value);
                    self.block(body);
                }
                ExprKind::Is { scrut, .. } => self.expr(scrut),
                _ => {}
            }
        }
    }

    let empty_env = HashMap::new();
    for r in roots.iter_mut() {
        let local_vars: HashSet<String> = r.params.iter().map(|p| p.name.clone()).collect();
        let mut rw = SpecRewriter {
            hofs: &hofs,
            top_fns: &top_fns,
            lam_metas,
            fn_effects,
            param_env: &empty_env,
            local_vars,
            specs: &mut specs,
            queue: &mut queue,
            keep_base: &mut keep_base,
        };
        rw.block(&mut r.body);
    }
    for t in prog.tests.iter_mut() {
        let mut rw = SpecRewriter {
            hofs: &hofs,
            top_fns: &top_fns,
            lam_metas,
            fn_effects,
            param_env: &empty_env,
            local_vars: HashSet::new(),
            specs: &mut specs,
            queue: &mut queue,
            keep_base: &mut keep_base,
        };
        rw.block(&mut t.body);
    }

    let mut specialized_fns = Vec::new();
    let mut spec_counts: BTreeMap<String, usize> = BTreeMap::new();
    while let Some(spec_name) = queue.pop_front() {
        let (hof_name, fn_bindings) = specs[&spec_name].clone();
        *spec_counts.entry(hof_name.clone()).or_insert(0) += 1;
        let orig = &hofs[&hof_name];
        let mut f = orig.clone();
        f.name = spec_name;
        f.tparams = Vec::new();

        let fn_param_set: HashSet<usize> = fn_bindings.iter().map(|(i, _)| *i).collect();
        let mut new_params: Vec<Param> = orig
            .params
            .iter()
            .enumerate()
            .filter(|(i, _)| !fn_param_set.contains(i))
            .map(|(_, p)| p.clone())
            .collect();
        let mut param_env = HashMap::new();
        let mut eff_var_map: HashMap<String, BTreeSet<String>> = HashMap::new();
        let declared_eff_vars = hof_eff_vars.get(&hof_name).cloned().unwrap_or_else(|| fn_eff_vars_mono(orig));

        for (pidx, callable) in &fn_bindings {
            let orig_p = &orig.params[*pidx];
            let mut extra_cap_names = Vec::new();
            for (cidx, cap) in callable.cap_params.iter().enumerate() {
                let cap_param_name = format!("__cap_{}_{}", pidx, cidx);
                new_params.push(Param {
                    name: cap_param_name.clone(),
                    ty: cap.param_ty.clone(),
                    read: cap.is_borrow,
                });
                extra_cap_names.push(cap_param_name);
            }
            for eff in crate::parser::fn_type_effects(&orig_p.ty) {
                if declared_eff_vars.contains(&eff) || !crate::checker::is_known_or_foreign_effect(&eff) {
                    eff_var_map.entry(eff).or_default().extend(callable.cap_effects.iter().cloned());
                }
            }
            param_env.insert(
                orig_p.name.clone(),
                (
                    callable.target_fn.clone(),
                    extra_cap_names,
                    callable.cap_params.clone(),
                    callable.cap_effects.clone(),
                ),
            );
        }
        f.params = new_params;
        if let Some(es) = f.effects.take() {
            let mut concrete: BTreeSet<String> = BTreeSet::new();
            for e in es {
                if let Some(repl) = eff_var_map.get(&e) {
                    concrete.extend(repl.iter().cloned());
                } else if !declared_eff_vars.contains(&e) {
                    concrete.insert(e);
                }
            }
            f.effects = Some(concrete.into_iter().collect());
        }
        let local_vars: HashSet<String> = f.params.iter().map(|p| p.name.clone()).collect();
        let mut rw = SpecRewriter {
            hofs: &hofs,
            top_fns: &top_fns,
            lam_metas,
            fn_effects,
            param_env: &param_env,
            local_vars,
            specs: &mut specs,
            queue: &mut queue,
            keep_base: &mut keep_base,
        };
        rw.block(&mut f.body);
        specialized_fns.push(f);
    }

    for k in keep_base {
        if let Some(orig) = hofs.get(&k) {
            roots.push(orig.clone());
        }
    }
    roots.extend(specialized_fns);
    prog.fns = roots;
    spec_counts
}

fn subst_effects_in_type(t: &Type, ev_map: &HashMap<String, Vec<String>>) -> Type {
    if t.name == "fn" && !t.args.is_empty() {
        let new_args: Vec<Type> = t.args.iter().map(|a| subst_effects_in_type(a, ev_map)).collect();
        let existing = crate::parser::fn_type_effects(t);
        let is_idemp = crate::parser::fn_type_is_idempotent(t);
        let mut effs: BTreeSet<String> = BTreeSet::new();
        for e in existing {
            if let Some(repl) = ev_map.get(&e) {
                effs.extend(repl.iter().cloned());
            } else {
                effs.insert(e);
            }
        }
        let mut src_parts = Vec::new();
        if is_idemp {
            src_parts.push("#idempotent".to_string());
        }
        if !effs.is_empty() {
            src_parts.push(format!("with:{}", effs.into_iter().collect::<Vec<_>>().join(",")));
        }
        let source = if src_parts.is_empty() { None } else { Some(src_parts.join("|")) };
        return Type { name: t.name.clone(), args: new_args, source, region: t.region.clone() };
    }
    if t.args.is_empty() {
        return t.clone();
    }
    Type {
        name: t.name.clone(),
        args: t.args.iter().map(|a| subst_effects_in_type(a, ev_map)).collect(),
        source: t.source.clone(),
        region: t.region.clone(),
    }
}

fn specialize_effect_vars_in_escaping_hofs(
    prog: &mut Program,
    fn_effects: &HashMap<String, Vec<String>>,
    hof_eff_vars: &HashMap<String, HashSet<String>>,
) -> usize {
    let templates: HashMap<String, FnDef> = prog
        .fns
        .iter()
        .filter(|f| hof_eff_vars.get(&f.name).is_some_and(|evs| !evs.is_empty()))
        .map(|f| (f.name.clone(), f.clone()))
        .collect();
    if templates.is_empty() {
        return 0;
    }

    let mut roots: Vec<FnDef> = prog
        .fns
        .iter()
        .filter(|f| !templates.contains_key(&f.name))
        .cloned()
        .collect();
    let mut specs: BTreeMap<String, FnDef> = BTreeMap::new();
    let mut queue: VecDeque<(String, HashMap<String, Vec<String>>)> = VecDeque::new();

    struct EffSpecRw<'a> {
        templates: &'a HashMap<String, FnDef>,
        hof_eff_vars: &'a HashMap<String, HashSet<String>>,
        fn_effects: &'a HashMap<String, Vec<String>>,
        local_fn_effs: HashMap<String, Vec<String>>,
        specs: &'a mut BTreeMap<String, FnDef>,
        queue: &'a mut VecDeque<(String, HashMap<String, Vec<String>>)>,
    }

    impl EffSpecRw<'_> {
        fn arg_effects(&self, e: &Expr) -> Vec<String> {
            match &e.kind {
                ExprKind::Call { name, .. } if name.starts_with("__callable#") => {
                    let target = name.trim_start_matches("__callable#");
                    self.fn_effects.get(target).cloned().unwrap_or_default()
                }
                ExprKind::Var(n) => {
                    if let Some(es) = self.local_fn_effs.get(n) {
                        es.clone()
                    } else {
                        self.fn_effects.get(n).cloned().unwrap_or_default()
                    }
                }
                _ => Vec::new(),
            }
        }

        fn specialize_target(&mut self, name: &mut String, args: &[Expr]) {
            let Some(tmpl) = self.templates.get(name.as_str()) else { return };
            let evs = &self.hof_eff_vars[name.as_str()];
            let mut ev_map: HashMap<String, Vec<String>> = HashMap::new();
            for (i, p) in tmpl.params.iter().enumerate() {
                if is_fn_type(&p.ty) {
                    let peffs = crate::parser::fn_type_effects(&p.ty);
                    let arg_effs = args.get(i).map(|a| self.arg_effects(a)).unwrap_or_default();
                    for pe in peffs {
                        if evs.contains(&pe) {
                            let entry = ev_map.entry(pe).or_default();
                            for ae in &arg_effs {
                                if !entry.contains(ae) {
                                    entry.push(ae.clone());
                                }
                            }
                            entry.sort();
                        }
                    }
                }
            }
            for ev in evs {
                ev_map.entry(ev.clone()).or_default();
            }
            let mut keys: Vec<String> = ev_map.keys().cloned().collect();
            keys.sort();
            let suffix: Vec<String> = keys.iter().map(|k| ev_map[k].join("_")).collect();
            let spec_name = format!("{}$eff_{}", name, suffix.join("__"));
            if !self.specs.contains_key(&spec_name) {
                let mut nf = tmpl.clone();
                nf.name = spec_name.clone();
                nf.tparams.clear();
                for p in nf.params.iter_mut() {
                    p.ty = subst_effects_in_type(&p.ty, &ev_map);
                }
                nf.ret = nf.ret.as_ref().map(|r| subst_effects_in_type(r, &ev_map));
                if let Some(es) = nf.effects.take() {
                    let mut concrete: BTreeSet<String> = BTreeSet::new();
                    for e in es {
                        if let Some(repl) = ev_map.get(&e) {
                            concrete.extend(repl.iter().cloned());
                        } else if !evs.contains(&e) {
                            concrete.insert(e);
                        }
                    }
                    nf.effects = Some(concrete.into_iter().collect());
                }
                self.specs.insert(spec_name.clone(), nf);
                self.queue.push_back((spec_name.clone(), ev_map));
            }
            *name = spec_name;
        }

        fn block(&mut self, b: &mut Block) {
            let mut added = Vec::new();
            for s in b.stmts.iter_mut() {
                match s {
                    Stmt::Let { name, ty, value, .. } | Stmt::Var { name, ty, value, .. } => {
                        self.expr(value);
                        if let Some(t) = ty.as_ref().filter(|t| is_fn_type(t)) {
                            if !self.local_fn_effs.contains_key(name) {
                                added.push(name.clone());
                            }
                            self.local_fn_effs.insert(name.clone(), crate::parser::fn_type_effects(t));
                        } else {
                            let es = self.arg_effects(value);
                            if !es.is_empty() {
                                if !self.local_fn_effs.contains_key(name) {
                                    added.push(name.clone());
                                }
                                self.local_fn_effs.insert(name.clone(), es);
                            }
                        }
                    }
                    Stmt::LetPair { value, .. }
                    | Stmt::LetFields { value, .. }
                    | Stmt::Assign { value, .. }
                    | Stmt::SetVar { value, .. }
                    | Stmt::Expr(value)
                    | Stmt::Discard(value)
                    | Stmt::Return(value, _) => self.expr(value),
                    Stmt::IndexAssign { index, value, .. } => {
                        self.expr(index);
                        self.expr(value);
                    }
                    Stmt::While { cond, body, .. } => {
                        self.expr(cond);
                        self.block(body);
                    }
                    Stmt::Break(_) | Stmt::Continue(_) => {}
                }
            }
            if let Some(t) = b.tail.as_mut() {
                self.expr(t);
            }
            for k in added {
                self.local_fn_effs.remove(&k);
            }
        }

        fn expr(&mut self, e: &mut Expr) {
            match &mut e.kind {
                ExprKind::Call { name, .. } if name == "race" || name == "retry" => {}
                ExprKind::Call { name, args, .. } => {
                    for a in args.iter_mut() {
                        self.expr(a);
                    }
                    self.specialize_target(name, args);
                }
                ExprKind::Spawn { name, args } => {
                    for a in args.iter_mut() {
                        self.expr(a);
                    }
                    self.specialize_target(name, args);
                }
                ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } | ExprKind::VecLit(args) => {
                    for a in args {
                        self.expr(a);
                    }
                }
                ExprKind::Method { recv, args, .. } => {
                    self.expr(recv);
                    for a in args {
                        self.expr(a);
                    }
                }
                ExprKind::Binary { lhs, rhs, .. } => {
                    self.expr(lhs);
                    self.expr(rhs);
                }
                ExprKind::Neg(x, _)
                | ExprKind::Not(x)
                | ExprKind::BitNot(x, _)
                | ExprKind::Try(x, _)
                | ExprKind::Field { base: x, .. }
                | ExprKind::Decode { arg: x, .. } => self.expr(x),
                ExprKind::Index { base, index } => {
                    self.expr(base);
                    self.expr(index);
                }
                ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => {
                    for (_, fe) in fields {
                        self.expr(fe);
                    }
                }
                ExprKind::If { cond, then, els } => {
                    self.expr(cond);
                    self.block(then);
                    if let Some(el) = els {
                        self.block(el);
                    }
                }
                ExprKind::Match { scrut, arms } => {
                    self.expr(scrut);
                    for a in arms {
                        self.expr(&mut a.body);
                    }
                }
                ExprKind::Select { arms, .. } => {
                    for a in arms {
                        match &mut a.kind {
                            crate::parser::SelectArmKind::Recv { chan, .. }
                            | crate::parser::SelectArmKind::CtxDone { ctx: chan, .. }
                            | crate::parser::SelectArmKind::After(chan) => self.expr(chan),
                            crate::parser::SelectArmKind::Send { chan, val } => {
                                self.expr(chan);
                                self.expr(val);
                            }
                            crate::parser::SelectArmKind::Default => {}
                        }
                        self.expr(&mut a.body);
                    }
                }
                ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => self.block(b),
                ExprKind::With { value, body, .. } => {
                    self.expr(value);
                    self.block(body);
                }
                ExprKind::Is { scrut, .. } => self.expr(scrut),
                _ => {}
            }
        }
    }

    for r in roots.iter_mut() {
        let mut local_fn_effs = HashMap::new();
        for p in &r.params {
            if is_fn_type(&p.ty) {
                local_fn_effs.insert(p.name.clone(), crate::parser::fn_type_effects(&p.ty));
            }
        }
        let mut rw = EffSpecRw {
            templates: &templates,
            hof_eff_vars,
            fn_effects,
            local_fn_effs,
            specs: &mut specs,
            queue: &mut queue,
        };
        rw.block(&mut r.body);
    }
    for t in prog.tests.iter_mut() {
        let mut rw = EffSpecRw {
            templates: &templates,
            hof_eff_vars,
            fn_effects,
            local_fn_effs: HashMap::new(),
            specs: &mut specs,
            queue: &mut queue,
        };
        rw.block(&mut t.body);
    }

    while let Some((spec_name, _ev_map)) = queue.pop_front() {
        let mut f = specs.get(&spec_name).unwrap().clone();
        let mut local_fn_effs = HashMap::new();
        for p in &f.params {
            if is_fn_type(&p.ty) {
                local_fn_effs.insert(p.name.clone(), crate::parser::fn_type_effects(&p.ty));
            }
        }
        let mut rw = EffSpecRw {
            templates: &templates,
            hof_eff_vars,
            fn_effects,
            local_fn_effs,
            specs: &mut specs,
            queue: &mut queue,
        };
        rw.block(&mut f.body);
        specs.insert(spec_name, f);
    }

    let count = specs.len();
    roots.extend(specs.into_values());
    prog.fns = roots;
    count
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum FlowSlot {
    FnParam(String, usize),
    FnRet(String),
    StructField(String, String),
    EnumPayload(String, String, usize),
    Var(String, String),
    Callable(String),
    TopFnExpr(String, usize),
    BranchGroup(String, usize),
}

#[derive(Debug, Clone)]
enum DefunTarget {
    Lambda { lam_name: String, caps: Vec<LamCaptureMeta> },
    TopFn { fn_name: String },
}

fn fnv1a_hex12(s: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{:012x}", h & 0xFFFF_FFFF_FFFF)
}

fn clean_ast_type(t: &Type) -> Type {
    if t.name == "fn" && !t.args.is_empty() {
        let args = t.args.iter().map(clean_ast_type).collect();
        let effs = crate::parser::fn_type_effects(t);
        let source = if effs.is_empty() { None } else { Some(format!("with:{}", effs.join(","))) };
        return Type { name: "fn".to_string(), args, source, region: None };
    }
    Type {
        name: t.name.clone(),
        args: t.args.iter().map(clean_ast_type).collect(),
        source: None,
        region: t.region.clone(),
    }
}

fn fn_sig_key_str(t: &Type) -> String {
    let c = clean_ast_type(t);
    let ps: Vec<String> = c.args[..c.args.len().saturating_sub(1)].iter().map(type_text_clean).collect();
    let r = c.args.last().map(type_text_clean).unwrap_or_else(|| "Unit".to_string());
    let mut effs = crate::parser::fn_type_effects(&c);
    effs.sort();
    effs.dedup();
    format!("fn({}):{}|with:{}", ps.join(","), r, effs.join(","))
}

fn type_text_clean(t: &Type) -> String {
    if t.name == "fn" && !t.args.is_empty() {
        return fn_sig_key_str(t);
    }
    if t.args.is_empty() {
        t.name.clone()
    } else {
        let inner: Vec<String> = t.args.iter().map(type_text_clean).collect();
        format!("{}[{}]", t.name, inner.join(","))
    }
}

struct UnionFind {
    parent: HashMap<FlowSlot, FlowSlot>,
}

impl UnionFind {
    fn new() -> Self {
        Self { parent: HashMap::new() }
    }
    fn find(&mut self, x: FlowSlot) -> FlowSlot {
        let Some(p) = self.parent.get(&x).cloned() else {
            self.parent.insert(x.clone(), x.clone());
            return x;
        };
        if p == x {
            return x;
        }
        let r = self.find(p);
        self.parent.insert(x, r.clone());
        r
    }
    fn union(&mut self, a: FlowSlot, b: FlowSlot) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb {
            self.parent.insert(ra, rb);
        }
    }
}

fn defunctionalize_escaping_closures(
    prog: &mut Program,
    lam_metas: &HashMap<String, Vec<LamCaptureMeta>>,
    fn_effects: &HashMap<String, Vec<String>>,
) -> usize {
    let fn_names: HashSet<String> = prog.fns.iter().map(|f| f.name.clone()).collect();
    let mut need = prog.structs.iter().any(|s| s.fields.iter().any(|(_, t)| type_has_fn_ty(t)))
        || prog.enums.iter().any(|e| e.variants.iter().any(|(_, ts)| ts.iter().any(type_has_fn_ty)))
        || prog.fns.iter().any(|f| {
            f.params.iter().any(|p| type_has_fn_ty(&p.ty)) || f.ret.as_ref().is_some_and(type_has_fn_ty)
        });
    if !need {
        fn has_callables(b: &Block, fn_names: &HashSet<String>) -> bool {
            fn ex(e: &Expr, fn_names: &HashSet<String>) -> bool {
                match &e.kind {
                    ExprKind::Call { name, args, .. } if name == "race" || name == "retry" => false,
                    ExprKind::Call { name, args, .. } if name == "channel" && args.len() >= 2 => ex(&args[0], fn_names),
                    ExprKind::Call { name, args, .. } => name.starts_with("__callable#") || args.iter().any(|a| ex(a, fn_names)),
                    ExprKind::Var(n) => fn_names.contains(n),
                    ExprKind::Spawn { args, .. } | ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } | ExprKind::VecLit(args) => args.iter().any(|a| ex(a, fn_names)),
                    ExprKind::Method { recv, args, .. } => ex(recv, fn_names) || args.iter().any(|a| ex(a, fn_names)),
                    ExprKind::Binary { lhs, rhs, .. } => ex(lhs, fn_names) || ex(rhs, fn_names),
                    ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _) | ExprKind::Field { base: x, .. } | ExprKind::Decode { arg: x, .. } | ExprKind::Is { scrut: x, .. } => ex(x, fn_names),
                    ExprKind::Index { base, index } => ex(base, fn_names) || ex(index, fn_names),
                    ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => fields.iter().any(|(_, fe)| ex(fe, fn_names)),
                    ExprKind::If { cond, then, els } => ex(cond, fn_names) || has_callables(then, fn_names) || els.as_ref().is_some_and(|b| has_callables(b, fn_names)),
                    ExprKind::Match { scrut, arms } => ex(scrut, fn_names) || arms.iter().any(|a| ex(&a.body, fn_names)),
                    ExprKind::Select { arms, .. } => arms.iter().any(|a| ex(&a.body, fn_names)),
                    ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => has_callables(b, fn_names),
                    ExprKind::With { value, body, .. } => ex(value, fn_names) || has_callables(body, fn_names),
                    _ => false,
                }
            }
            b.stmts.iter().any(|s| match s {
                Stmt::Let { ty, value, .. } | Stmt::Var { ty, value, .. } => ty.as_ref().is_some_and(type_has_fn_ty) || ex(value, fn_names),
                Stmt::LetPair { value, .. } | Stmt::LetFields { value, .. } | Stmt::Assign { value, .. } | Stmt::SetVar { value, .. } | Stmt::Expr(value) | Stmt::Discard(value) | Stmt::Return(value, _) => ex(value, fn_names),
                Stmt::IndexAssign { index, value, .. } => ex(index, fn_names) || ex(value, fn_names),
                Stmt::While { cond, body, .. } => ex(cond, fn_names) || has_callables(body, fn_names),
                Stmt::Break(_) | Stmt::Continue(_) => false,
            }) || b.tail.as_deref().is_some_and(|t| ex(t, fn_names))
        }
        need = prog.fns.iter().any(|f| has_callables(&f.body, &fn_names)) || prog.tests.iter().any(|t| has_callables(&t.body, &fn_names));
    }
    if !need {
        return 0;
    }

    let fn_sigs: HashMap<String, FnDef> = prog.fns.iter().map(|f| (f.name.clone(), f.clone())).collect();
    let struct_fields: HashMap<String, HashMap<String, Type>> = prog
        .structs
        .iter()
        .map(|s| (s.name.clone(), s.fields.iter().cloned().collect()))
        .collect();
    let enum_variants: HashMap<String, HashMap<String, Vec<Type>>> = prog
        .enums
        .iter()
        .map(|e| (e.name.clone(), e.variants.iter().cloned().collect()))
        .collect();

    let mut uf = UnionFind::new();
    let mut slot_types: HashMap<FlowSlot, Type> = HashMap::new();
    let mut targets_by_slot: HashMap<FlowSlot, DefunTarget> = HashMap::new();
    let mut top_fn_counter: usize = 0;

    fn extract_inner_fn(t: &Type) -> Option<Type> {
        if t.name == "fn" && !t.args.is_empty() {
            return Some(t.clone());
        }
        t.args.iter().find_map(extract_inner_fn)
    }

    for s in &prog.structs {
        for (fname, fty) in &s.fields {
            if let Some(ft) = extract_inner_fn(fty) {
                let slot = FlowSlot::StructField(s.name.clone(), fname.clone());
                uf.find(slot.clone());
                slot_types.insert(slot.clone(), clean_ast_type(&ft));
            }
        }
    }
    for e in &prog.enums {
        for (vname, pts) in &e.variants {
            for (idx, pt) in pts.iter().enumerate() {
                if let Some(ft) = extract_inner_fn(pt) {
                    let slot = FlowSlot::EnumPayload(e.name.clone(), vname.clone(), idx);
                    uf.find(slot.clone());
                    slot_types.insert(slot.clone(), clean_ast_type(&ft));
                }
            }
        }
    }
    for f in &prog.fns {
        for (idx, p) in f.params.iter().enumerate() {
            if let Some(ft) = extract_inner_fn(&p.ty) {
                let slot = FlowSlot::FnParam(f.name.clone(), idx);
                uf.find(slot.clone());
                slot_types.insert(slot.clone(), clean_ast_type(&ft));
                if p.ty.name == "fn" {
                    let vslot = FlowSlot::Var(f.name.clone(), p.name.clone());
                    uf.union(vslot.clone(), slot);
                }
            }
        }
        if let Some(ret) = &f.ret {
            if let Some(ft) = extract_inner_fn(ret) {
                let slot = FlowSlot::FnRet(f.name.clone());
                uf.find(slot.clone());
                slot_types.insert(slot.clone(), clean_ast_type(&ft));
            }
        }
    }

    fn collect_pat_binds(pat: &Pat, out: &mut Vec<String>) {
        match pat {
            Pat::Wild | Pat::Lit(..) => {}
            Pat::Bind(n) => {
                if n != "_" {
                    out.push(n.clone());
                }
            }
            Pat::Variant { binds, .. } => {
                for b in binds {
                    if b != "_" {
                        out.push(b.clone());
                    }
                }
            }
            Pat::Or(ps) | Pat::Nest { subs: ps, .. } => {
                for p in ps {
                    collect_pat_binds(p, out);
                }
            }
        }
    }

    fn collect_select_arm_binds(kind: &crate::parser::SelectArmKind, out: &mut Vec<String>) {
        match kind {
            crate::parser::SelectArmKind::Recv { bind, .. }
            | crate::parser::SelectArmKind::CtxDone { bind, .. } => {
                if !bind.is_empty() && bind != "_" {
                    out.push(bind.clone());
                }
            }
            _ => {}
        }
    }

    struct Collector<'a> {
        owner: &'a str,
        fn_sigs: &'a HashMap<String, FnDef>,
        lam_metas: &'a HashMap<String, Vec<LamCaptureMeta>>,
        fn_effects: &'a HashMap<String, Vec<String>>,
        struct_fields: &'a HashMap<String, HashMap<String, Type>>,
        enum_variants: &'a HashMap<String, HashMap<String, Vec<Type>>>,
        locals: HashSet<String>,
        uf: &'a mut UnionFind,
        slot_types: &'a mut HashMap<FlowSlot, Type>,
        targets_by_slot: &'a mut HashMap<FlowSlot, DefunTarget>,
        top_fn_counter: &'a mut usize,
        branch_counter: usize,
    }

    impl Collector<'_> {
        fn expr_slot(&mut self, e: &Expr) -> Option<FlowSlot> {
            match &e.kind {
                ExprKind::Call { name, .. } if name.starts_with("__callable#") => {
                    let lam = name.trim_start_matches("__callable#").to_string();
                    let slot = FlowSlot::Callable(lam.clone());
                    self.uf.find(slot.clone());
                    let caps = self.lam_metas.get(&lam).cloned().unwrap_or_default();
                    if let Some(lf) = self.fn_sigs.get(&lam) {
                        let fn_pcount = lf.params.len().saturating_sub(caps.len());
                        let mut args: Vec<Type> = lf.params[..fn_pcount].iter().map(|p| p.ty.clone()).collect();
                        args.push(lf.ret.clone().unwrap_or_else(|| simple_type("Unit", vec![])));
                        let effs = self.fn_effects.get(&lam).cloned().unwrap_or_default();
                        let src = if effs.is_empty() { None } else { Some(format!("with:{}", effs.join(","))) };
                        self.slot_types.entry(slot.clone()).or_insert_with(|| Type {
                            name: "fn".to_string(),
                            args,
                            source: src,
                            region: None,
                        });
                    }
                    self.targets_by_slot.insert(slot.clone(), DefunTarget::Lambda { lam_name: lam, caps });
                    Some(slot)
                }
                ExprKind::Var(n) => {
                    if self.locals.contains(n) {
                        let s = FlowSlot::Var(self.owner.to_string(), n.clone());
                        self.uf.find(s.clone());
                        Some(s)
                    } else if let Some(tf) = self.fn_sigs.get(n) {
                        let id = *self.top_fn_counter;
                        *self.top_fn_counter += 1;
                        let slot = FlowSlot::TopFnExpr(self.owner.to_string(), id);
                        self.uf.find(slot.clone());
                        let mut args: Vec<Type> = tf.params.iter().map(|p| p.ty.clone()).collect();
                        args.push(tf.ret.clone().unwrap_or_else(|| simple_type("Unit", vec![])));
                        let effs = self.fn_effects.get(n).or(tf.effects.as_ref()).cloned().unwrap_or_default();
                        let src = if effs.is_empty() { None } else { Some(format!("with:{}", effs.join(","))) };
                        self.slot_types.insert(slot.clone(), Type { name: "fn".to_string(), args, source: src, region: None });
                        self.targets_by_slot.insert(slot.clone(), DefunTarget::TopFn { fn_name: n.clone() });
                        Some(slot)
                    } else {
                        None
                    }
                }
                ExprKind::Field { base, name } => {
                    if let ExprKind::Var(bn) = &base.kind {
                        if let Some(f) = self.fn_sigs.get(self.owner) {
                            let bty = f.params.iter().find(|p| p.name == *bn).map(|p| peel_wrapper_ty(&p.ty).name.clone());
                            if let Some(sname) = bty {
                                if self.struct_fields.get(&sname).is_some_and(|fs| fs.get(name).is_some_and(type_has_fn_ty)) {
                                    return Some(FlowSlot::StructField(sname, name.clone()));
                                }
                            }
                        }
                    }
                    for (sname, fs) in self.struct_fields {
                        if fs.get(name).is_some_and(type_has_fn_ty) {
                            return Some(FlowSlot::StructField(sname.clone(), name.clone()));
                        }
                    }
                    None
                }
                ExprKind::Call { name, .. } => {
                    if self.fn_sigs.get(name).and_then(|f| f.ret.as_ref()).is_some_and(type_has_fn_ty) {
                        Some(FlowSlot::FnRet(name.clone()))
                    } else {
                        None
                    }
                }
                ExprKind::If { then, els, .. } => {
                    let bid = self.branch_counter;
                    self.branch_counter += 1;
                    let gslot = FlowSlot::BranchGroup(self.owner.to_string(), bid);
                    self.uf.find(gslot.clone());
                    if let Some(t) = then.tail.as_deref() {
                        if let Some(ts) = self.expr_slot(t) {
                            self.uf.union(gslot.clone(), ts);
                        }
                    }
                    if let Some(el) = els.as_ref().and_then(|b| b.tail.as_deref()) {
                        if let Some(es) = self.expr_slot(el) {
                            self.uf.union(gslot.clone(), es);
                        }
                    }
                    Some(gslot)
                }
                ExprKind::Match { arms, .. } => {
                    let bid = self.branch_counter;
                    self.branch_counter += 1;
                    let gslot = FlowSlot::BranchGroup(self.owner.to_string(), bid);
                    self.uf.find(gslot.clone());
                    for a in arms {
                        if let Some(aslot) = self.expr_slot(&a.body) {
                            self.uf.union(gslot.clone(), aslot);
                        }
                    }
                    Some(gslot)
                }
                ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => {
                    b.tail.as_deref().and_then(|t| self.expr_slot(t))
                }
                ExprKind::Index { base, .. } => self.expr_slot(base),
                _ => None,
            }
        }

        fn visit_block(&mut self, b: &Block, ret_slot: Option<&FlowSlot>) -> Option<FlowSlot> {
            let mut added = Vec::new();
            for s in &b.stmts {
                match s {
                    Stmt::Let { name, ty, value, .. } | Stmt::Var { name, ty, value, .. } => {
                        let rslot = self.visit_expr(value, None);
                        if self.locals.insert(name.clone()) {
                            added.push(name.clone());
                        }
                        let vslot = FlowSlot::Var(self.owner.to_string(), name.clone());
                        if let Some(ft) = ty.as_ref().and_then(extract_inner_fn) {
                            self.uf.find(vslot.clone());
                            self.slot_types.insert(vslot.clone(), clean_ast_type(&ft));
                        }
                        if let Some(rs) = rslot {
                            self.uf.union(vslot, rs);
                        }
                    }
                    Stmt::LetPair { tx, rx, value, .. } => {
                        self.visit_expr(value, None);
                        for bname in [tx, rx] {
                            if bname != "_" && self.locals.insert(bname.clone()) {
                                added.push(bname.clone());
                            }
                        }
                    }
                    Stmt::LetFields { fields, value, .. } => {
                        self.visit_expr(value, None);
                        for fld in fields {
                            if fld != "_" && self.locals.insert(fld.clone()) {
                                added.push(fld.clone());
                            }
                        }
                    }
                    Stmt::Assign { base, value, .. } => {
                        if let Some(rs) = self.visit_expr(value, None) {
                            self.uf.union(FlowSlot::Var(self.owner.to_string(), base.clone()), rs);
                        }
                    }
                    Stmt::SetVar { name, value, .. } => {
                        if let Some(rs) = self.visit_expr(value, None) {
                            self.uf.union(FlowSlot::Var(self.owner.to_string(), name.clone()), rs);
                        }
                    }
                    Stmt::Return(value, _) => {
                        self.visit_expr(value, ret_slot);
                    }
                    Stmt::Expr(value) | Stmt::Discard(value) => {
                        self.visit_expr(value, None);
                    }
                    Stmt::IndexAssign { index, value, .. } => {
                        self.visit_expr(index, None);
                        self.visit_expr(value, None);
                    }
                    Stmt::While { cond, body, .. } => {
                        self.visit_expr(cond, None);
                        self.visit_block(body, ret_slot);
                    }
                    Stmt::Break(_) | Stmt::Continue(_) => {}
                }
            }
            let tail_slot = b.tail.as_ref().and_then(|t| self.visit_expr(t, ret_slot));
            for k in added {
                self.locals.remove(&k);
            }
            tail_slot
        }

        fn visit_expr(&mut self, e: &Expr, target: Option<&FlowSlot>) -> Option<FlowSlot> {
            match &e.kind {
                ExprKind::Call { name, args, .. } if name.starts_with("__callable#") => {
                    let es = self.expr_slot(e);
                    if let (Some(ts), Some(s)) = (target, &es) {
                        self.uf.union(ts.clone(), s.clone());
                    }
                    let lam_name = name.trim_start_matches("__callable#").to_string();
                    let cap_len = args.len();
                    let total_params = self.fn_sigs.get(&lam_name).map(|f| f.params.len()).unwrap_or(cap_len);
                    let non_cap = total_params.saturating_sub(cap_len);
                    for (ci, a) in args.iter().enumerate() {
                        let cap_slot = FlowSlot::FnParam(lam_name.clone(), non_cap + ci);
                        self.visit_expr(a, Some(&cap_slot));
                    }
                    es
                }
                ExprKind::Call { name, .. } if name == "race" || name == "retry" => None,
                ExprKind::Call { name, args, .. } if name == "channel" && args.len() >= 2 => {
                    self.visit_expr(&args[0], None);
                    None
                }
                ExprKind::Call { name, args, .. } => {
                    if name == "send" && args.len() == 2 {
                        let ch_slot = self.visit_expr(&args[0], None);
                        self.visit_expr(&args[1], ch_slot.as_ref());
                        return None;
                    }
                    let has_sig = self.fn_sigs.get(name);
                    for (i, a) in args.iter().enumerate() {
                        let pslot = has_sig
                            .and_then(|f| f.params.get(i))
                            .filter(|p| type_has_fn_ty(&p.ty))
                            .map(|_| FlowSlot::FnParam(name.clone(), i));
                        self.visit_expr(a, pslot.as_ref());
                    }
                    let es = self.fn_sigs.get(name).and_then(|f| f.ret.as_ref()).is_some_and(type_has_fn_ty)
                        .then(|| FlowSlot::FnRet(name.clone()));
                    if let (Some(ts), Some(s)) = (target, &es) {
                        self.uf.union(ts.clone(), s.clone());
                    }
                    es
                }
                ExprKind::Spawn { name, args } => {
                    let has_sig = self.fn_sigs.get(name);
                    for (i, a) in args.iter().enumerate() {
                        let pslot = has_sig
                            .and_then(|f| f.params.get(i))
                            .filter(|p| type_has_fn_ty(&p.ty))
                            .map(|_| FlowSlot::FnParam(name.clone(), i));
                        self.visit_expr(a, pslot.as_ref());
                    }
                    None
                }
                ExprKind::StructLit { name, fields } => {
                    let fs = self.struct_fields.get(name);
                    for (fname, fe) in fields {
                        let fslot = fs
                            .and_then(|m| m.get(fname))
                            .filter(|t| type_has_fn_ty(t))
                            .map(|_| FlowSlot::StructField(name.clone(), fname.clone()));
                        self.visit_expr(fe, fslot.as_ref());
                    }
                    None
                }
                ExprKind::Variant { ty, name, args } => {
                    let vs = self.enum_variants.get(ty).and_then(|m| m.get(name));
                    for (i, a) in args.iter().enumerate() {
                        let pslot = vs
                            .and_then(|pts| pts.get(i))
                            .filter(|t| type_has_fn_ty(t))
                            .map(|_| FlowSlot::EnumPayload(ty.clone(), name.clone(), i));
                        self.visit_expr(a, pslot.as_ref());
                    }
                    None
                }
                ExprKind::VecLit(args) => {
                    let first_slot = args.first().and_then(|a| self.visit_expr(a, None));
                    for a in args.iter().skip(1) {
                        self.visit_expr(a, first_slot.as_ref());
                    }
                    None
                }
                ExprKind::Var(_) => {
                    let es = self.expr_slot(e);
                    if let (Some(ts), Some(s)) = (target, &es) {
                        self.uf.union(ts.clone(), s.clone());
                    }
                    es
                }
                ExprKind::Field { base, .. } => {
                    self.visit_expr(base, None);
                    let es = self.expr_slot(e);
                    if let (Some(ts), Some(s)) = (target, &es) {
                        self.uf.union(ts.clone(), s.clone());
                    }
                    es
                }
                ExprKind::Method { recv, args, .. } => {
                    self.visit_expr(recv, None);
                    for a in args {
                        self.visit_expr(a, None);
                    }
                    None
                }
                ExprKind::StaticCall { args, .. } => {
                    for a in args {
                        self.visit_expr(a, None);
                    }
                    None
                }
                ExprKind::Binary { lhs, rhs, .. } => {
                    self.visit_expr(lhs, None);
                    self.visit_expr(rhs, None);
                    None
                }
                ExprKind::Neg(x, _)
                | ExprKind::Not(x)
                | ExprKind::BitNot(x, _)
                | ExprKind::Try(x, _)
                | ExprKind::Decode { arg: x, .. } => {
                    self.visit_expr(x, None);
                    None
                }
                ExprKind::Index { base, index } => {
                    let bs = self.visit_expr(base, None);
                    self.visit_expr(index, None);
                    if let (Some(ts), Some(s)) = (target, &bs) {
                        self.uf.union(ts.clone(), s.clone());
                    }
                    bs
                }
                ExprKind::NewIn { fields, .. } => {
                    for (_, fe) in fields {
                        self.visit_expr(fe, None);
                    }
                    None
                }
                ExprKind::If { cond, then, els } => {
                    self.visit_expr(cond, None);
                    let bid = self.branch_counter;
                    self.branch_counter += 1;
                    let gslot = FlowSlot::BranchGroup(self.owner.to_string(), bid);
                    self.uf.find(gslot.clone());
                    if let Some(ts) = target {
                        self.uf.union(ts.clone(), gslot.clone());
                    }
                    self.visit_block(then, Some(&gslot));
                    if let Some(el) = els {
                        self.visit_block(el, Some(&gslot));
                    }
                    Some(gslot)
                }
                ExprKind::Match { scrut, arms } => {
                    self.visit_expr(scrut, None);
                    let bid = self.branch_counter;
                    self.branch_counter += 1;
                    let gslot = FlowSlot::BranchGroup(self.owner.to_string(), bid);
                    self.uf.find(gslot.clone());
                    if let Some(ts) = target {
                        self.uf.union(ts.clone(), gslot.clone());
                    }
                    for arm in arms {
                        let mut binds = Vec::new();
                        collect_pat_binds(&arm.pat, &mut binds);
                        let mut added = Vec::new();
                        for b in binds {
                            if self.locals.insert(b.clone()) {
                                added.push(b);
                            }
                        }
                        self.visit_expr(&arm.body, Some(&gslot));
                        for k in added {
                            self.locals.remove(&k);
                        }
                    }
                    Some(gslot)
                }
                ExprKind::Select { arms, .. } => {
                    for arm in arms {
                        match &arm.kind {
                            crate::parser::SelectArmKind::Recv { chan, .. }
                            | crate::parser::SelectArmKind::CtxDone { ctx: chan, .. }
                            | crate::parser::SelectArmKind::After(chan) => {
                                self.visit_expr(chan, None);
                            }
                            crate::parser::SelectArmKind::Send { chan, val } => {
                                self.visit_expr(chan, None);
                                self.visit_expr(val, None);
                            }
                            crate::parser::SelectArmKind::Default => {}
                        }
                        let mut binds = Vec::new();
                        collect_select_arm_binds(&arm.kind, &mut binds);
                        let mut added = Vec::new();
                        for b in binds {
                            if self.locals.insert(b.clone()) {
                                added.push(b);
                            }
                        }
                        self.visit_expr(&arm.body, target);
                        for k in added {
                            self.locals.remove(&k);
                        }
                    }
                    None
                }
                ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => {
                    self.visit_block(b, target)
                }
                ExprKind::With { name, value, body, .. } => {
                    self.visit_expr(value, None);
                    let added = name != "_" && self.locals.insert(name.clone());
                    let r = self.visit_block(body, target);
                    if added {
                        self.locals.remove(name);
                    }
                    r
                }
                ExprKind::Is { scrut, .. } => {
                    self.visit_expr(scrut, None);
                    None
                }
                _ => None,
            }
        }
    }

    for f in &prog.fns {
        let mut locals: HashSet<String> = f.params.iter().map(|p| p.name.clone()).collect();
        if let Some(caps_meta) = lam_metas.get(&f.name) {
            for c in caps_meta {
                locals.insert(c.name.clone());
            }
        }
        let mut fn_top_counter = 0usize;
        let ret_slot = f.ret.as_ref().filter(|r| type_has_fn_ty(r)).map(|_| FlowSlot::FnRet(f.name.clone()));
        let mut c = Collector {
            owner: &f.name,
            fn_sigs: &fn_sigs,
            lam_metas,
            fn_effects,
            struct_fields: &struct_fields,
            enum_variants: &enum_variants,
            locals,
            uf: &mut uf,
            slot_types: &mut slot_types,
            targets_by_slot: &mut targets_by_slot,
            top_fn_counter: &mut fn_top_counter,
            branch_counter: 0,
        };
        c.visit_block(&f.body, ret_slot.as_ref());
    }
    let _ = &mut top_fn_counter;
    for t in &prog.tests {
        let tname = format!("test#{}", t.line);
        let mut test_top_counter = 0usize;
        let mut c = Collector {
            owner: &tname,
            fn_sigs: &fn_sigs,
            lam_metas,
            fn_effects,
            struct_fields: &struct_fields,
            enum_variants: &enum_variants,
            locals: HashSet::new(),
            uf: &mut uf,
            slot_types: &mut slot_types,
            targets_by_slot: &mut targets_by_slot,
            top_fn_counter: &mut test_top_counter,
            branch_counter: 0,
        };
        c.visit_block(&t.body, None);
    }

    // Group all slots by connected component root.
    let all_slots: Vec<FlowSlot> = uf.parent.keys().cloned().collect();
    let mut comp_slots: BTreeMap<FlowSlot, Vec<FlowSlot>> = BTreeMap::new();
    for s in all_slots {
        let r = uf.find(s.clone());
        comp_slots.entry(r).or_default().push(s);
    }

    let mut slot_to_enum: HashMap<FlowSlot, String> = HashMap::new();
    let mut target_to_variant: HashMap<FlowSlot, (String, String)> = HashMap::new();
    let mut synth_enums: Vec<EnumDef> = Vec::new();
    let mut synth_fns: Vec<FnDef> = Vec::new();
    let mut synth_enum_cap_slots: HashMap<(String, String, usize), FlowSlot> = HashMap::new();
    let mut used_enum_names: HashSet<String> = prog.enums.iter().map(|e| e.name.clone()).collect();

    for (root, slots) in &comp_slots {
        let mut fn_ty: Option<Type> = None;
        for s in slots {
            if let Some(t) = slot_types.get(s) {
                if fn_ty.is_none() || matches!(s, FlowSlot::FnParam(..) | FlowSlot::FnRet(..) | FlowSlot::StructField(..)) {
                    fn_ty = Some(t.clone());
                    if matches!(s, FlowSlot::FnParam(..) | FlowSlot::FnRet(..) | FlowSlot::StructField(..)) {
                        break;
                    }
                }
            }
        }
        let Some(fn_ty) = fn_ty else { continue };
        let mut targets: Vec<(FlowSlot, DefunTarget)> = slots
            .iter()
            .filter_map(|s| targets_by_slot.get(s).map(|t| (s.clone(), t.clone())))
            .collect();
        targets.sort_by(|a, b| a.0.cmp(&b.0));

        // Deduplicate identical lambda/top_fn variants within one family while preserving target mapping.
        let is_once = targets.iter().any(|(_, t)| match t {
            DefunTarget::Lambda { caps, .. } => caps.iter().any(|c| c.is_move),
            DefunTarget::TopFn { .. } => false,
        });

        let mut variant_sig_keys = Vec::new();
        for (_, t) in &targets {
            match t {
                DefunTarget::Lambda { lam_name, caps } => {
                    let cs: Vec<String> = caps.iter().map(|c| type_text_clean(&c.param_ty)).collect();
                    variant_sig_keys.push(format!("L:{}({})", lam_name, cs.join(",")));
                }
                DefunTarget::TopFn { fn_name } => {
                    variant_sig_keys.push(format!("F:{}", fn_name));
                }
            }
        }
        variant_sig_keys.sort();
        let hash_input = format!("{}|once={}|{}", fn_sig_key_str(&fn_ty), is_once, variant_sig_keys.join(";"));
        let base_enum_name = format!("Fn${}", fnv1a_hex12(&hash_input));
        let mut enum_name = base_enum_name.clone();
        let mut disambig = 1usize;
        while !used_enum_names.insert(enum_name.clone()) {
            enum_name = format!("{}_{}", base_enum_name, disambig);
            disambig += 1;
        }

        for s in slots {
            slot_to_enum.insert(s.clone(), enum_name.clone());
        }

        let mut variants: Vec<(String, Vec<Type>)> = Vec::new();
        let mut target_variant_by_key: HashMap<String, (String, DefunTarget)> = HashMap::new();
        let mut match_arms: Vec<Arm> = Vec::new();

        let (p_asts, ret_ast) = if fn_ty.args.is_empty() {
            (&[][..], simple_type("Unit", vec![]))
        } else {
            let (ps, r) = fn_ty.args.split_at(fn_ty.args.len() - 1);
            (ps, r[0].clone())
        };
        let fn_effs = crate::parser::fn_type_effects(&fn_ty);

        for (slot, t) in targets {
            let key = match &t {
                DefunTarget::Lambda { lam_name, .. } => format!("L:{}", lam_name),
                DefunTarget::TopFn { fn_name } => format!("F:{}", fn_name),
            };
            let vname = if let Some((existing_v, _)) = target_variant_by_key.get(&key) {
                existing_v.clone()
            } else {
                let vn = format!("V{}", variants.len());
                let payload_tys: Vec<Type> = match &t {
                    DefunTarget::Lambda { caps, .. } => caps.iter().map(|c| clean_ast_type(&c.param_ty)).collect(),
                    DefunTarget::TopFn { .. } => Vec::new(),
                };
                variants.push((vn.clone(), payload_tys));
                let mut binds = Vec::new();
                let mut call_args: Vec<Expr> = (0..p_asts.len())
                    .map(|pi| Expr { line: 0, kind: ExprKind::Var(format!("__p{}", pi)) })
                    .collect();
                match &t {
                    DefunTarget::Lambda { lam_name, caps } => {
                        let total_p = fn_sigs.get(lam_name).map(|f| f.params.len()).unwrap_or(caps.len());
                        let non_cap = total_p.saturating_sub(caps.len());
                        for ci in 0..caps.len() {
                            synth_enum_cap_slots.insert(
                                (enum_name.clone(), vn.clone(), ci),
                                FlowSlot::FnParam(lam_name.clone(), non_cap + ci),
                            );
                            let cname = format!("__c{}", ci);
                            binds.push(cname.clone());
                            call_args.push(Expr { line: 0, kind: ExprKind::Var(cname) });
                        }
                        match_arms.push(Arm {
                            line: 0,
                            pat: Pat::Variant { ty: enum_name.clone(), name: vn.clone(), binds },
                            body: Expr {
                                line: 0,
                                kind: ExprKind::Call {
                                    name: lam_name.clone(),
                                    args: call_args,
                                    inst: inst_site(),
                                },
                            },
                        });
                    }
                    DefunTarget::TopFn { fn_name } => {
                        match_arms.push(Arm {
                            line: 0,
                            pat: Pat::Variant { ty: enum_name.clone(), name: vn.clone(), binds: Vec::new() },
                            body: Expr {
                                line: 0,
                                kind: ExprKind::Call {
                                    name: fn_name.clone(),
                                    args: call_args,
                                    inst: inst_site(),
                                },
                            },
                        });
                    }
                }
                target_variant_by_key.insert(key, (vn.clone(), t));
                vn
            };
            target_to_variant.insert(slot, (enum_name.clone(), vname));
        }

        if variants.is_empty() {
            variants.push(("Empty".to_string(), Vec::new()));
            let _ = root;
        } else {
            let mut call_params = Vec::with_capacity(1 + p_asts.len());
            let self_ty = if is_once {
                simple_type("unique", vec![simple_type(&enum_name, vec![])])
            } else {
                simple_type(&enum_name, vec![])
            };
            call_params.push(Param { name: "__f".to_string(), ty: self_ty, read: false });
            for (pi, pt) in p_asts.iter().enumerate() {
                let cty = clean_ast_type(pt);
                call_params.push(Param {
                    name: format!("__p{}", pi),
                    read: cty.name == "borrow",
                    ty: cty,
                });
            }
            synth_fns.push(FnDef {
                name: format!("{}$call", enum_name),
                is_pub: false,
                idempotent: false,
                impl_method: false,
                bodyless: false,
                nocancel: false,
                pkg: String::new(),
                tparams: Vec::new(),
                params: call_params,
                ret: Some(clean_ast_type(&ret_ast)),
                infer_ret: false,
                effects: Some(fn_effs),
                read_default: false,
                attrs: Vec::new(),
                body: Block {
                    stmts: Vec::new(),
                    tail: Some(Box::new(Expr {
                        line: 0,
                        kind: ExprKind::Match {
                            scrut: Box::new(Expr { line: 0, kind: ExprKind::Var("__f".to_string()) }),
                            arms: match_arms,
                        },
                    })),
                },
                line: 0,
            });
        }
        synth_enums.push(EnumDef {
            borrowed_port: false,
            tparams: Vec::new(),
            name: enum_name,
            unique: is_once,
            variants,
            line: 0,
        });
    }

    if synth_enums.is_empty() {
        return 0;
    }

    // Rewrite types and expressions across the entire program using the synthesized enum mapping.
    fn rewrite_type_with_slot(t: &Type, slot_enum: Option<&str>, sig_fallback: &HashMap<String, String>) -> Type {
        if t.name == "fn" && !t.args.is_empty() {
            if let Some(en) = slot_enum {
                return simple_type(en, vec![]);
            }
            let key = fn_sig_key_str(t);
            if let Some(en) = sig_fallback.get(&key) {
                return simple_type(en, vec![]);
            }
            return t.clone();
        }
        if t.args.is_empty() {
            return t.clone();
        }
        Type {
            name: t.name.clone(),
            args: t.args.iter().map(|a| rewrite_type_with_slot(a, slot_enum, sig_fallback)).collect(),
            source: t.source.clone(),
            region: t.region.clone(),
        }
    }

    let mut sig_fallback: HashMap<String, String> = HashMap::new();
    for (slot, en) in &slot_to_enum {
        if let Some(ft) = slot_types.get(slot) {
            sig_fallback.entry(fn_sig_key_str(ft)).or_insert_with(|| en.clone());
        }
    }

    for s in prog.structs.iter_mut() {
        for (fname, fty) in s.fields.iter_mut() {
            let slot = FlowSlot::StructField(s.name.clone(), fname.clone());
            let en = slot_to_enum.get(&slot).map(String::as_str);
            *fty = rewrite_type_with_slot(fty, en, &sig_fallback);
        }
    }
    for e in prog.enums.iter_mut() {
        for (vname, pts) in e.variants.iter_mut() {
            for (idx, pt) in pts.iter_mut().enumerate() {
                let slot = FlowSlot::EnumPayload(e.name.clone(), vname.clone(), idx);
                let en = slot_to_enum.get(&slot).map(String::as_str);
                *pt = rewrite_type_with_slot(pt, en, &sig_fallback);
            }
        }
    }
    for e in synth_enums.iter_mut() {
        for (vname, pts) in e.variants.iter_mut() {
            for (ci, pt) in pts.iter_mut().enumerate() {
                let slot_en = synth_enum_cap_slots
                    .get(&(e.name.clone(), vname.clone(), ci))
                    .and_then(|s| slot_to_enum.get(s))
                    .map(String::as_str);
                *pt = rewrite_type_with_slot(pt, slot_en, &sig_fallback);
            }
        }
    }
    for f in synth_fns.iter_mut() {
        for p in f.params.iter_mut() {
            p.ty = rewrite_type_with_slot(&p.ty, None, &sig_fallback);
        }
        f.ret = f.ret.as_ref().map(|r| rewrite_type_with_slot(r, None, &sig_fallback));
    }

    struct BodyDefunRw<'a> {
        owner: &'a str,
        fn_names: &'a HashSet<String>,
        slot_to_enum: &'a HashMap<FlowSlot, String>,
        target_to_variant: &'a HashMap<FlowSlot, (String, String)>,
        sig_fallback: &'a HashMap<String, String>,
        locals: HashSet<String>,
        local_fn_enums: HashMap<String, String>,
        top_fn_counter: usize,
    }

    impl BodyDefunRw<'_> {
        fn block(&mut self, b: &mut Block) {
            let mut added_locals = Vec::new();
            let mut added = Vec::new();
            for s in b.stmts.iter_mut() {
                match s {
                    Stmt::Let { name, ty, value, .. } | Stmt::Var { name, ty, value, .. } => {
                        let slot = FlowSlot::Var(self.owner.to_string(), name.clone());
                        let en = self.slot_to_enum.get(&slot).cloned();
                        if let Some(t) = ty.as_mut() {
                            *t = rewrite_type_with_slot(t, en.as_deref(), self.sig_fallback);
                        }
                        self.expr(value);
                        if self.locals.insert(name.clone()) {
                            added_locals.push(name.clone());
                        }
                        if let Some(en) = en {
                            if !self.local_fn_enums.contains_key(name) {
                                added.push(name.clone());
                            }
                            self.local_fn_enums.insert(name.clone(), en);
                        }
                    }
                    Stmt::LetPair { tx, rx, value, .. } => {
                        self.expr(value);
                        for bname in [tx.as_str(), rx.as_str()] {
                            if bname != "_" && self.locals.insert(bname.to_string()) {
                                added_locals.push(bname.to_string());
                            }
                        }
                    }
                    Stmt::LetFields { fields, value, .. } => {
                        self.expr(value);
                        for fld in fields.iter() {
                            if fld != "_" && self.locals.insert(fld.clone()) {
                                added_locals.push(fld.clone());
                            }
                        }
                    }
                    Stmt::Assign { value, .. }
                    | Stmt::SetVar { value, .. }
                    | Stmt::Expr(value)
                    | Stmt::Discard(value)
                    | Stmt::Return(value, _) => self.expr(value),
                    Stmt::IndexAssign { index, value, .. } => {
                        self.expr(index);
                        self.expr(value);
                    }
                    Stmt::While { cond, body, .. } => {
                        self.expr(cond);
                        self.block(body);
                    }
                    Stmt::Break(_) | Stmt::Continue(_) => {}
                }
            }
            if let Some(t) = b.tail.as_mut() {
                self.expr(t);
            }
            for k in added {
                self.local_fn_enums.remove(&k);
            }
            for k in added_locals {
                self.locals.remove(&k);
            }
        }

        fn expr(&mut self, e: &mut Expr) {
            match &mut e.kind {
                ExprKind::Call { name, args, .. } if name.starts_with("__callable#") => {
                    let lam = name.trim_start_matches("__callable#").to_string();
                    for a in args.iter_mut() {
                        self.expr(a);
                    }
                    let slot = FlowSlot::Callable(lam);
                    if let Some((en, vn)) = self.target_to_variant.get(&slot).cloned() {
                        let taken_args = std::mem::take(args);
                        e.kind = ExprKind::Variant { ty: en, name: vn, args: taken_args };
                    }
                }
                ExprKind::Call { name, .. } if name == "race" || name == "retry" => {}
                ExprKind::Call { name, args, .. } if name == "channel" && args.len() >= 2 => {
                    self.expr(&mut args[0]);
                }
                ExprKind::Call { name, args, inst } => {
                    for a in args.iter_mut() {
                        self.expr(a);
                    }
                    if let Some(en) = self.local_fn_enums.get(name.as_str()).cloned() {
                        let line = e.line;
                        let mut new_args = Vec::with_capacity(1 + args.len());
                        new_args.push(Expr { line, kind: ExprKind::Var(name.clone()) });
                        new_args.append(args);
                        *name = format!("{}$call", en);
                        *args = new_args;
                        *inst.borrow_mut() = None;
                    }
                }
                ExprKind::Var(n) => {
                    if !self.locals.contains(n) && !self.local_fn_enums.contains_key(n) && self.fn_names.contains(n) {
                        let id = self.top_fn_counter;
                        self.top_fn_counter += 1;
                        let slot = FlowSlot::TopFnExpr(self.owner.to_string(), id);
                        if let Some((en, vn)) = self.target_to_variant.get(&slot).cloned() {
                            e.kind = ExprKind::Variant { ty: en, name: vn, args: Vec::new() };
                        }
                    }
                }
                ExprKind::Spawn { args, .. } | ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } | ExprKind::VecLit(args) => {
                    for a in args {
                        self.expr(a);
                    }
                }
                ExprKind::Method { recv, args, .. } => {
                    self.expr(recv);
                    for a in args {
                        self.expr(a);
                    }
                }
                ExprKind::Binary { lhs, rhs, .. } => {
                    self.expr(lhs);
                    self.expr(rhs);
                }
                ExprKind::Neg(x, _)
                | ExprKind::Not(x)
                | ExprKind::BitNot(x, _)
                | ExprKind::Try(x, _)
                | ExprKind::Field { base: x, .. }
                | ExprKind::Decode { arg: x, .. }
                | ExprKind::Is { scrut: x, .. } => self.expr(x),
                ExprKind::Index { base, index } => {
                    self.expr(base);
                    self.expr(index);
                }
                ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => {
                    for (_, fe) in fields {
                        self.expr(fe);
                    }
                }
                ExprKind::If { cond, then, els } => {
                    self.expr(cond);
                    self.block(then);
                    if let Some(el) = els {
                        self.block(el);
                    }
                }
                ExprKind::Match { scrut, arms } => {
                    self.expr(scrut);
                    for arm in arms {
                        let mut binds = Vec::new();
                        collect_pat_binds(&arm.pat, &mut binds);
                        let mut added = Vec::new();
                        for b in binds {
                            if self.locals.insert(b.clone()) {
                                added.push(b);
                            }
                        }
                        self.expr(&mut arm.body);
                        for k in added {
                            self.locals.remove(&k);
                        }
                    }
                }
                ExprKind::Select { arms, .. } => {
                    for arm in arms {
                        match &mut arm.kind {
                            crate::parser::SelectArmKind::Recv { chan, .. }
                            | crate::parser::SelectArmKind::CtxDone { ctx: chan, .. }
                            | crate::parser::SelectArmKind::After(chan) => self.expr(chan),
                            crate::parser::SelectArmKind::Send { chan, val } => {
                                self.expr(chan);
                                self.expr(val);
                            }
                            crate::parser::SelectArmKind::Default => {}
                        }
                        let mut binds = Vec::new();
                        collect_select_arm_binds(&arm.kind, &mut binds);
                        let mut added = Vec::new();
                        for b in binds {
                            if self.locals.insert(b.clone()) {
                                added.push(b);
                            }
                        }
                        self.expr(&mut arm.body);
                        for k in added {
                            self.locals.remove(&k);
                        }
                    }
                }
                ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => self.block(b),
                ExprKind::With { name, value, body, .. } => {
                    self.expr(value);
                    let added = name != "_" && self.locals.insert(name.clone());
                    self.block(body);
                    if added {
                        self.locals.remove(name.as_str());
                    }
                }
                _ => {}
            }
        }
    }

    for f in prog.fns.iter_mut() {
        let mut locals: HashSet<String> = f.params.iter().map(|p| p.name.clone()).collect();
        if let Some(caps_meta) = lam_metas.get(&f.name) {
            for c in caps_meta {
                locals.insert(c.name.clone());
            }
        }
        let mut local_fn_enums = HashMap::new();
        for (i, p) in f.params.iter_mut().enumerate() {
            let slot = FlowSlot::FnParam(f.name.clone(), i);
            let en = slot_to_enum.get(&slot).cloned();
            p.ty = rewrite_type_with_slot(&p.ty, en.as_deref(), &sig_fallback);
            if let Some(en) = en {
                local_fn_enums.insert(p.name.clone(), en);
            }
        }
        let rslot = FlowSlot::FnRet(f.name.clone());
        let ren = slot_to_enum.get(&rslot).map(String::as_str);
        f.ret = f.ret.as_ref().map(|r| rewrite_type_with_slot(r, ren, &sig_fallback));
        let mut rw = BodyDefunRw {
            owner: &f.name,
            fn_names: &fn_names,
            slot_to_enum: &slot_to_enum,
            target_to_variant: &target_to_variant,
            sig_fallback: &sig_fallback,
            locals,
            local_fn_enums,
            top_fn_counter: 0,
        };
        rw.block(&mut f.body);
    }
    for t in prog.tests.iter_mut() {
        let tname = format!("test#{}", t.line);
        let mut rw = BodyDefunRw {
            owner: &tname,
            fn_names: &fn_names,
            slot_to_enum: &slot_to_enum,
            target_to_variant: &target_to_variant,
            sig_fallback: &sig_fallback,
            locals: HashSet::new(),
            local_fn_enums: HashMap::new(),
            top_fn_counter: 0,
        };
        rw.block(&mut t.body);
    }

    let synthesized = synth_enums.len() + synth_fns.len();
    prog.enums.extend(synth_enums);
    prog.fns.extend(synth_fns);
    synthesized
}

// ----- fused iterator pipelines, for x in src, Pair, Map, Ordering, sort_by/key, collect_in -----

const ITER_ST_COMMON_SRC: &str = r#"
fn __st_len(m: borrow Bytes): Int {
    bytes_get_be(m, 0, 8)
}

fn __st_u64_shr(x: Int, k: Int): Int {
    (x >> k) & ((-1 << (64 - k)) ^ -1)
}

fn __st_u64_rotl(x: Int, r: Int): Int {
    (x << r) | ((x >> (64 - r)) & ((-1 << r) ^ -1))
}

fn __st_fmix(h0: Int): Int {
    var h = h0 ^ __st_u64_shr(h0, 33);
    h = wrapping_mul(h, -49064778989728563);
    h = h ^ __st_u64_shr(h, 33);
    h = wrapping_mul(h, -4265267296055464877);
    h ^ __st_u64_shr(h, 33)
}

fn __st_set_ctrl(m: var Bytes, s: Int, i: Int, c: Int) {
    bytes_put_be(m, 48 + i, 1, c);
    if i < 8 {
        bytes_put_be(m, 48 + s + i, 1, c);
    }
}
"#;

const ITER_ST_MI_SRC: &str = r#"
fn __st_h64_int(k: Int): Int {
    __st_fmix(k ^ -7046029254386353131)
}

fn __st_mi_new(max_entries: Int): Bytes {
    var cap = max_entries;
    if cap < 4 { cap = 4; }
    var s = 8;
    while s < cap * 2 {
        s = s * 2;
    }
    var m = bytes_new(56 + 5 * s + 16 * cap);
    bytes_put_be(m, 8, 8, s);
    bytes_put_be(m, 16, 8, cap);
    bytes_put_be(m, 24, 8, 8);
    bytes_put_be(m, 40, 8, 2);
    m
}

fn __st_mi_probe(m: borrow Bytes, k: Int, h: Int): Int {
    let s = bytes_get_be(m, 8, 8);
    let mask = s - 1;
    let tag = 128 | (h & 127);
    let idx0 = 56 + s;
    let ent0 = 56 + 5 * s;
    var i = (h >> 7) & mask;
    while true {
        let c = widen(bytes_get(m, 48 + i));
        if c == 0 {
            return -i - 1;
        }
        if c == tag {
            let e = bytes_get_be(m, idx0 + 4 * i, 4) - 1;
            if bytes_get_be(m, ent0 + 16 * e, 8) == k {
                return i;
            }
        }
        i = (i + 1) & mask;
    }
    -1
}

fn __st_mi_find(m: borrow Bytes, k: Int): Int {
    let slot = __st_mi_probe(m, k, __st_h64_int(k));
    if slot < 0 {
        return -1;
    }
    let s = bytes_get_be(m, 8, 8);
    bytes_get_be(m, 56 + s + 4 * slot, 4) - 1
}

fn __st_mi_key_at(m: borrow Bytes, e: Int): Int {
    let s = bytes_get_be(m, 8, 8);
    bytes_get_be(m, 56 + 5 * s + 16 * e, 8)
}

fn __st_mi_val_at(m: borrow Bytes, e: Int): Int {
    let s = bytes_get_be(m, 8, 8);
    bytes_get_be(m, 56 + 5 * s + 16 * e + 8, 8)
}

fn __st_mi_set_at(m: var Bytes, e: Int, v: Int) {
    let s = bytes_get_be(m, 8, 8);
    bytes_put_be(m, 56 + 5 * s + 16 * e + 8, 8, v);
}

fn __st_mi_inc_at(m: var Bytes, e: Int) {
    let cur = __st_mi_val_at(m, e);
    __st_mi_set_at(m, e, cur + 1);
}

fn __st_mi_full(m: borrow Bytes): Bool {
    bytes_get_be(m, 0, 8) >= bytes_get_be(m, 16, 8)
}

fn __st_mi_insert(m: var Bytes, k: Int, v: Int): Int {
    let h = __st_h64_int(k);
    let slot = __st_mi_probe(m, k, h);
    let s = bytes_get_be(m, 8, 8);
    if slot >= 0 {
        let e = bytes_get_be(m, 56 + s + 4 * slot, 4) - 1;
        bytes_put_be(m, 56 + 5 * s + 16 * e + 8, 8, v);
        return e;
    }
    let n = bytes_get_be(m, 0, 8);
    let j = -slot - 1;
    let at = 56 + 5 * s + 16 * n;
    bytes_put_be(m, at, 8, k);
    bytes_put_be(m, at + 8, 8, v);
    bytes_put_be(m, 56 + s + 4 * j, 4, n + 1);
    __st_set_ctrl(m, s, j, 128 | (h & 127));
    bytes_put_be(m, 0, 8, n + 1);
    n
}

fn __st_mi_grown(m: borrow Bytes): Bytes {
    let n = bytes_get_be(m, 0, 8);
    let old_cap = bytes_get_be(m, 16, 8);
    var cap = old_cap * 2;
    if cap < 8 { cap = 8; }
    var g = __st_mi_new(cap);
    let s = bytes_get_be(m, 8, 8);
    let ent0 = 56 + 5 * s;
    var e = 0;
    while e < n {
        let k = bytes_get_be(m, ent0 + 16 * e, 8);
        let v = bytes_get_be(m, ent0 + 16 * e + 8, 8);
        discard __st_mi_insert(g, k, v);
        e = e + 1;
    }
    g
}
"#;

const ITER_ST_HK_SRC: &str = r#"
fn __st_hk_new(max_entries: Int): Bytes {
    var cap = max_entries;
    if cap < 4 { cap = 4; }
    var s = 8;
    while s < cap * 2 {
        s = s * 2;
    }
    var m = bytes_new(56 + 5 * s + 32 * cap);
    bytes_put_be(m, 8, 8, s);
    bytes_put_be(m, 16, 8, cap);
    bytes_put_be(m, 40, 8, 2);
    m
}

fn __st_hk_ent(m: borrow Bytes, e: Int): Int {
    56 + 5 * bytes_get_be(m, 8, 8) + 32 * e
}

fn __st_hk_probe(m: borrow Bytes, kb: borrow Bytes, h: Int): Int {
    let s = bytes_get_be(m, 8, 8);
    let mask = s - 1;
    let tag = 128 | (h & 127);
    let idx0 = 56 + s;
    let ent0 = 56 + 5 * s;
    let klen = bytes_len(kb);
    var i = (h >> 7) & mask;
    while true {
        let c = widen(bytes_get(m, 48 + i));
        if c == 0 {
            return -i - 1;
        }
        if c == tag {
            let e = bytes_get_be(m, idx0 + 4 * i, 4) - 1;
            let at = ent0 + 32 * e;
            if bytes_get_be(m, at, 8) == h && bytes_get_be(m, at + 16, 8) == klen && bytes_eq(m, bytes_get_be(m, at + 8, 8), kb, 0, klen) {
                return i;
            }
        }
        i = (i + 1) & mask;
    }
    -1
}

fn __st_hk_find(m: borrow Bytes, kb: borrow Bytes): Int {
    let h = bytes_hash64(kb, 0, bytes_len(kb));
    let slot = __st_hk_probe(m, kb, h);
    if slot < 0 {
        return -1;
    }
    let s = bytes_get_be(m, 8, 8);
    bytes_get_be(m, 56 + s + 4 * slot, 4) - 1
}

fn __st_hk_val_at(m: borrow Bytes, e: Int): Int {
    bytes_get_be(m, __st_hk_ent(m, e) + 24, 8)
}

fn __st_hk_set_at(m: var Bytes, e: Int, v: Int) {
    let off = __st_hk_ent(m, e) + 24;
    bytes_put_be(m, off, 8, v);
}

fn __st_hk_inc_at(m: var Bytes, e: Int) {
    let cur = __st_hk_val_at(m, e);
    __st_hk_set_at(m, e, cur + 1);
}

fn __st_hk_full(m: borrow Bytes): Bool {
    bytes_get_be(m, 0, 8) >= bytes_get_be(m, 16, 8)
}

fn __st_hk_insert(m: var Bytes, kb: borrow Bytes, v: Int): Int {
    let klen = bytes_len(kb);
    let h = bytes_hash64(kb, 0, klen);
    let slot = __st_hk_probe(m, kb, h);
    let s = bytes_get_be(m, 8, 8);
    if slot >= 0 {
        let e = bytes_get_be(m, 56 + s + 4 * slot, 4) - 1;
        let off = __st_hk_ent(m, e) + 24;
        bytes_put_be(m, off, 8, v);
        return e;
    }
    let n = bytes_get_be(m, 0, 8);
    let j = -slot - 1;
    let at = __st_hk_ent(m, n);
    let koff = bytes_len(m);
    bytes_push_copy(m, kb, 0, klen);
    bytes_put_be(m, at, 8, h);
    bytes_put_be(m, at + 8, 8, koff);
    bytes_put_be(m, at + 16, 8, klen);
    bytes_put_be(m, at + 24, 8, v);
    bytes_put_be(m, 56 + s + 4 * j, 4, n + 1);
    __st_set_ctrl(m, s, j, 128 | (h & 127));
    bytes_put_be(m, 0, 8, n + 1);
    n
}

fn __st_hk_key_str(m: borrow Bytes, e: Int): Str {
    let at = __st_hk_ent(m, e);
    let koff = bytes_get_be(m, at + 8, 8);
    let klen = bytes_get_be(m, at + 16, 8);
    var kb = bytes_new(klen);
    bytes_copy(kb, 0, m, koff, klen);
    match str_from_bytes(kb) {
        Ok(s) => s,
        Err(_) => "",
    }
}

fn __st_hk_grown(m: borrow Bytes): Bytes {
    let n = bytes_get_be(m, 0, 8);
    let old_cap = bytes_get_be(m, 16, 8);
    var cap = old_cap * 2;
    if cap < 8 { cap = 8; }
    var g = __st_hk_new(cap);
    var e = 0;
    while e < n {
        let at = __st_hk_ent(m, e);
        let koff = bytes_get_be(m, at + 8, 8);
        let klen = bytes_get_be(m, at + 16, 8);
        let v = bytes_get_be(m, at + 24, 8);
        var kb = bytes_new(klen);
        bytes_copy(kb, 0, m, koff, klen);
        discard __st_hk_insert(g, kb, v);
        e = e + 1;
    }
    g
}
"#;

const ITER_STR_LT_SRC: &str = r#"
fn __iter_str_lt(a: Str, b: Str): Bool {
    let ba = bytes_from_str(a);
    let bb = bytes_from_str(b);
    let na = bytes_len(ba);
    let nb = bytes_len(bb);
    let n = if na < nb { na } else { nb };
    var i = 0;
    while i < n {
        let ca = widen(bytes_get(ba, i));
        let cb = widen(bytes_get(bb, i));
        if ca < cb { return true; }
        if ca > cb { return false; }
        i = i + 1;
    }
    na < nb
}
"#;

#[derive(Clone, Debug, PartialEq, Eq)]
enum MTy {
    Int,
    Float,
    Bool,
    Str,
    Unit,
    Width(String),
    Vec(Box<MTy>),
    Slice(Box<MTy>),
    Bytes,
    Option(Box<MTy>),
    Result(Box<MTy>, Box<MTy>),
    Pair(Box<MTy>, Box<MTy>),
    Map(Box<MTy>, Box<MTy>),
    Iter(Box<MTy>),
    Iter2(Box<MTy>, Box<MTy>),
    FnRet(Box<MTy>),
    Named(String),
    Arena,
    Unknown,
}

impl MTy {
    fn from_ast(t: &Type) -> Self {
        let mut cur = t;
        while matches!(cur.name.as_str(), "borrow" | "var" | "unique" | "own") && cur.args.len() == 1 {
            cur = &cur.args[0];
        }
        match cur.name.as_str() {
            "Int" => MTy::Int,
            "Float" => MTy::Float,
            "Bool" => MTy::Bool,
            "Str" | "String" => MTy::Str,
            "Unit" => MTy::Unit,
            n @ ("Int8" | "Int16" | "Int32" | "Int64" | "UInt8" | "UInt16" | "UInt32" | "UInt64") => MTy::Width(n.to_string()),
            "Bytes" => MTy::Bytes,
            "arena" | "Arena" => MTy::Arena,
            "Vec" if cur.args.len() == 1 => MTy::Vec(Box::new(MTy::from_ast(&cur.args[0]))),
            "Slice" if cur.args.len() == 1 => MTy::Slice(Box::new(MTy::from_ast(&cur.args[0]))),
            "Slice" if cur.args.is_empty() => MTy::Bytes,
            "Option" if cur.args.len() == 1 => MTy::Option(Box::new(MTy::from_ast(&cur.args[0]))),
            "Result" if cur.args.len() == 2 => MTy::Result(Box::new(MTy::from_ast(&cur.args[0])), Box::new(MTy::from_ast(&cur.args[1]))),
            "Pair" if cur.args.len() == 2 => MTy::Pair(Box::new(MTy::from_ast(&cur.args[0])), Box::new(MTy::from_ast(&cur.args[1]))),
            "Map" if cur.args.len() == 2 => MTy::Map(Box::new(MTy::from_ast(&cur.args[0])), Box::new(MTy::from_ast(&cur.args[1]))),
            "Iter" if cur.args.len() == 1 => MTy::Iter(Box::new(MTy::from_ast(&cur.args[0]))),
            "Iter2" if cur.args.len() == 2 => MTy::Iter2(Box::new(MTy::from_ast(&cur.args[0])), Box::new(MTy::from_ast(&cur.args[1]))),
            "fn" if !cur.args.is_empty() => MTy::FnRet(Box::new(MTy::from_ast(cur.args.last().unwrap()))),
            "" => MTy::Unknown,
            other => MTy::Named(other.to_string()),
        }
    }

    fn mangle(&self) -> String {
        match self {
            MTy::Int => "Int".to_string(),
            MTy::Float => "Float".to_string(),
            MTy::Bool => "Bool".to_string(),
            MTy::Str => "Str".to_string(),
            MTy::Unit => "Unit".to_string(),
            MTy::Width(w) => w.clone(),
            MTy::Bytes => "Bytes".to_string(),
            MTy::Arena => "Arena".to_string(),
            MTy::Vec(x) => format!("Vec${}", x.mangle()),
            MTy::Slice(x) => format!("Slice${}", x.mangle()),
            MTy::Option(x) => format!("Option${}", x.mangle()),
            MTy::Result(e, x) => format!("Result${}${}", e.mangle(), x.mangle()),
            MTy::Pair(a, b) => format!("Pair${}${}", a.mangle(), b.mangle()),
            MTy::Map(k, v) => format!("Map${}${}", k.mangle(), v.mangle()),
            MTy::Iter(x) => format!("Iter${}", x.mangle()),
            MTy::Iter2(a, b) => format!("Iter2${}${}", a.mangle(), b.mangle()),
            MTy::FnRet(r) => format!("FnRet${}", r.mangle()),
            MTy::Named(n) => n.clone(),
            MTy::Unknown => "Int".to_string(),
        }
    }

    fn pair_struct_name(a: &MTy, b: &MTy) -> String {
        format!("Pair${}${}", a.mangle(), b.mangle())
    }

    fn map_struct_name(k: &MTy, v: &MTy) -> String {
        if let MTy::Vec(a) = v {
            format!("MapVec${}${}", k.mangle(), a.mangle())
        } else {
            format!("Map${}${}", k.mangle(), v.mangle())
        }
    }

    fn to_ast_type(&self) -> Type {
        let simple = |name: &str, args: Vec<Type>| Type { name: name.to_string(), args, source: None, region: None };
        match self {
            MTy::Int | MTy::Unknown => simple("Int", vec![]),
            MTy::Float => simple("Float", vec![]),
            MTy::Bool => simple("Bool", vec![]),
            MTy::Str => simple("Str", vec![]),
            MTy::Unit => simple("Unit", vec![]),
            MTy::Width(w) => simple(w, vec![]),
            MTy::Bytes => simple("Bytes", vec![]),
            MTy::Arena => simple("Arena", vec![]),
            MTy::Vec(x) => simple("Vec", vec![x.to_ast_type()]),
            MTy::Slice(x) => simple("Slice", vec![x.to_ast_type()]),
            MTy::Option(x) => simple("Option", vec![x.to_ast_type()]),
            MTy::Result(e, x) => simple("Result", vec![e.to_ast_type(), x.to_ast_type()]),
            MTy::Pair(a, b) => simple(&MTy::pair_struct_name(a, b), vec![]),
            MTy::Map(k, v) => simple(&MTy::map_struct_name(k, v), vec![]),
            MTy::Iter(x) => simple("Iter", vec![x.to_ast_type()]),
            MTy::Iter2(a, b) => simple("Iter2", vec![a.to_ast_type(), b.to_ast_type()]),
            MTy::FnRet(r) => simple("fn", vec![r.to_ast_type()]),
            MTy::Named(n) => simple(n, vec![]),
        }
    }

    fn holds_unique(&self, struct_unique: &HashMap<String, bool>) -> bool {
        match self {
            MTy::Vec(_) | MTy::Slice(_) | MTy::Bytes | MTy::Map(..) => true,
            MTy::Option(x) => x.holds_unique(struct_unique),
            MTy::Result(e, x) => e.holds_unique(struct_unique) || x.holds_unique(struct_unique),
            MTy::Pair(a, b) => a.holds_unique(struct_unique) || b.holds_unique(struct_unique),
            MTy::Named(n) => struct_unique.get(n).copied().unwrap_or(false),
            _ => false,
        }
    }
}

struct MonoCatalog {
    structs: HashMap<String, Vec<(String, MTy)>>,
    struct_unique: HashMap<String, bool>,
    enums: HashMap<String, Vec<(String, Vec<MTy>)>>,
    fn_sigs: HashMap<String, (Vec<MTy>, MTy)>,
    statics: HashMap<String, MTy>,
    seq_impls: HashMap<String, (String, String, MTy)>,
    ord_impls: HashMap<String, String>,
    encode_impls: HashMap<String, String>,
    convert_impls: HashMap<(String, String), String>,
}

impl MonoCatalog {
    fn from_prog(prog: &Program) -> Self {
        let mut structs = HashMap::new();
        let mut struct_unique = HashMap::new();
        for s in &prog.structs {
            let fs = s.fields.iter().map(|(n, t)| (n.clone(), MTy::from_ast(t))).collect();
            structs.insert(s.name.clone(), fs);
            struct_unique.insert(s.name.clone(), s.unique || s.resource);
        }
        let mut enums = HashMap::new();
        for e in &prog.enums {
            let vs = e
                .variants
                .iter()
                .map(|(vn, ps)| (vn.clone(), ps.iter().map(MTy::from_ast).collect()))
                .collect();
            enums.insert(e.name.clone(), vs);
        }
        let mut fn_sigs = HashMap::new();
        for f in &prog.fns {
            let ps = f.params.iter().map(|p| MTy::from_ast(&p.ty)).collect();
            let rt = f.ret.as_ref().map_or(MTy::Unit, MTy::from_ast);
            fn_sigs.insert(f.name.clone(), (ps, rt));
        }
        let mut statics = HashMap::new();
        for st in &prog.statics {
            statics.insert(st.name.clone(), MTy::from_ast(&st.ty));
        }
        let mut ord_impls = HashMap::new();
        let mut encode_impls = HashMap::new();
        let mut seq_candidates: HashMap<String, Vec<String>> = HashMap::new();
        for ti in &prog.trait_impls {
            if ti.trait_name == "Ord" && ti.methods.iter().any(|m| m == "lt") {
                ord_impls.insert(ti.type_name.clone(), format!("Ord::lt[{}]", ti.type_name));
            }
            if ti.trait_name == "Encode" && ti.methods.iter().any(|m| m == "encode") {
                encode_impls.insert(ti.type_name.clone(), format!("Encode::encode[{}]", ti.type_name));
            }
            if ti.methods.iter().any(|m| m == "len") && ti.methods.iter().any(|m| m == "at") {
                seq_candidates.entry(ti.type_name.clone()).or_default().push(ti.trait_name.clone());
            }
        }
        let mut seq_impls = HashMap::new();
        for (tn, trs) in seq_candidates {
            for tr in trs {
                let lf = format!("{}::len[{}]", tr, tn);
                let af = format!("{}::at[{}]", tr, tn);
                if let (Some((_, lret)), Some((_, aret))) = (fn_sigs.get(&lf), fn_sigs.get(&af)) {
                    if *lret == MTy::Int {
                        seq_impls.insert(tn.clone(), (lf, af, aret.clone()));
                        break;
                    }
                }
            }
        }
        let mut convert_impls = HashMap::new();
        for c in &prog.converts {
            if c.has_method {
                convert_impls.insert((c.from.clone(), c.to.clone()), format!("convert[{},{}]", c.from, c.to));
            }
        }
        Self { structs, struct_unique, enums, fn_sigs, statics, seq_impls, ord_impls, encode_impls, convert_impls }
    }
}

struct FuseCtx<'a> {
    cat: &'a MonoCatalog,
    vars: Vec<(String, MTy)>,
    next_id: usize,
    fused_count: usize,
    need_ordering: bool,
    need_str_lt: bool,
    need_st_mi: bool,
    need_st_hk: bool,
    expected_err: Option<MTy>,
    synth_pairs: &'a mut BTreeMap<String, (MTy, MTy)>,
    synth_maps: &'a mut BTreeMap<String, (MTy, MTy)>,
    synth_mapvecs: &'a mut BTreeMap<String, (MTy, MTy)>,
}

#[derive(Clone)]
enum SizeHint {
    Exact(Expr),
    AtMost(Expr),
    Unknown,
}

impl SizeHint {
    fn clamp_at_most(self) -> Self {
        match self {
            SizeHint::Exact(e) | SizeHint::AtMost(e) => SizeHint::AtMost(e),
            SizeHint::Unknown => SizeHint::Unknown,
        }
    }
}

#[allow(dead_code)]
#[derive(Clone)]
struct SliceView {
    src: Expr,
    off_var: String,
    len_var: String,
    is_bytes: bool,
    elem_ty: MTy,
}

#[allow(dead_code)]
#[derive(Clone)]
enum IterSrc {
    Range { lo: Expr, hi: Expr },
    Vec { src: Expr, elem_ty: MTy },
    Slice { src: Expr, elem_ty: MTy },
    Bytes { src: Expr },
    SubSlice { src: Expr, lo: Expr, len: Expr, is_bytes: bool, elem_ty: MTy },
    Option { src: Expr, elem_ty: MTy },
    Result { src: Expr, elem_ty: MTy },
    Seq { src: Expr, len_fn: String, at_fn: String, elem_ty: MTy },
    MapKeys { map: Expr, k_ty: MTy, v_ty: MTy },
    MapValues { map: Expr, k_ty: MTy, v_ty: MTy },
    MapEntries { map: Expr, k_ty: MTy, v_ty: MTy },
}

#[allow(dead_code)]
#[derive(Clone)]
enum IterStage {
    Map(Expr, MTy),
    Filter(Expr),
    FilterMap(Expr, MTy),
    FlatMap(Expr, MTy),
    Flatten(MTy),
    Scan(Expr, Expr, MTy, MTy),
    Take(Expr),
    TakeWhile(Expr),
    Skip(Expr),
    SkipWhile(Expr),
    StepBy(Expr),
    Enumerate,
    Chunks(Expr, bool, MTy),
    Windows(Expr, bool, MTy),
    Inspect(Expr),
}

#[derive(Clone)]
enum Pipeline {
    Single {
        src: IterSrc,
        stages: Vec<IterStage>,
        elem_ty: MTy,
        is_pair2: Option<(MTy, MTy)>,
    },
    Chain {
        left: Box<Pipeline>,
        right: Box<Pipeline>,
        post_stages: Vec<IterStage>,
        elem_ty: MTy,
        is_pair2: Option<(MTy, MTy)>,
    },
    Zip {
        left: Box<Pipeline>,
        right: Box<Pipeline>,
        stages: Vec<IterStage>,
        a_ty: MTy,
        b_ty: MTy,
        out_ty: MTy,
        is_pair2: Option<(MTy, MTy)>,
    },
}

fn is_inlineable_iter_tmp(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Call { name, .. } if name.starts_with("__lam#") || name == "__range" => true,
        ExprKind::Method { name, .. } => matches!(
            name.as_str(),
            "iter" | "into_iter" | "map" | "filter" | "filter_map" | "flat_map" | "flatten"
                | "scan" | "take" | "take_while" | "skip" | "skip_while" | "step_by"
                | "enumerate" | "zip" | "chain" | "chunks" | "windows" | "inspect"
                | "keys" | "values" | "entries"
        ),
        ExprKind::Var(n) if n.starts_with("tmp#") => true,
        ExprKind::Block(b) if b.stmts.is_empty() => b.tail.as_deref().is_some_and(is_inlineable_iter_tmp),
        _ => false,
    }
}

fn inline_tmp_iter_chains_block(b: &mut Block, outer_hoisted: &mut HashMap<String, Expr>) {
    fn subst_e(
        e: &mut Expr,
        local_hoisted: &mut HashMap<String, Expr>,
        outer_hoisted: &mut HashMap<String, Expr>,
    ) {
        match &mut e.kind {
            ExprKind::Var(n) => {
                if let Some(val) = local_hoisted.remove(n).or_else(|| outer_hoisted.remove(n)) {
                    *e = val;
                }
            }
            ExprKind::Call { args, .. } | ExprKind::Spawn { args, .. } | ExprKind::Variant { args, .. }
            | ExprKind::StaticCall { args, .. } | ExprKind::VecLit(args) => {
                for a in args {
                    subst_e(a, local_hoisted, outer_hoisted);
                }
            }
            ExprKind::Method { recv, args, .. } => {
                subst_e(recv, local_hoisted, outer_hoisted);
                for a in args {
                    subst_e(a, local_hoisted, outer_hoisted);
                }
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                subst_e(lhs, local_hoisted, outer_hoisted);
                subst_e(rhs, local_hoisted, outer_hoisted);
            }
            ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _)
            | ExprKind::Decode { arg: x, .. } | ExprKind::Field { base: x, .. } => subst_e(x, local_hoisted, outer_hoisted),
            ExprKind::Index { base, index } => {
                subst_e(base, local_hoisted, outer_hoisted);
                subst_e(index, local_hoisted, outer_hoisted);
            }
            ExprKind::Is { scrut, .. } => subst_e(scrut, local_hoisted, outer_hoisted),
            ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => {
                for (_, fe) in fields {
                    subst_e(fe, local_hoisted, outer_hoisted);
                }
            }
            ExprKind::If { cond, then, els } => {
                subst_e(cond, local_hoisted, outer_hoisted);
                inline_tmp_iter_chains_block_with(then, local_hoisted, outer_hoisted);
                if let Some(el) = els {
                    inline_tmp_iter_chains_block_with(el, local_hoisted, outer_hoisted);
                }
            }
            ExprKind::Match { scrut, arms } => {
                subst_e(scrut, local_hoisted, outer_hoisted);
                for arm in arms {
                    subst_e(&mut arm.body, local_hoisted, outer_hoisted);
                }
            }
            ExprKind::Select { arms, .. } => {
                for arm in arms {
                    match &mut arm.kind {
                        crate::parser::SelectArmKind::Recv { chan, .. }
                        | crate::parser::SelectArmKind::CtxDone { ctx: chan, .. }
                        | crate::parser::SelectArmKind::After(chan) => subst_e(chan, local_hoisted, outer_hoisted),
                        crate::parser::SelectArmKind::Send { chan, val } => {
                            subst_e(chan, local_hoisted, outer_hoisted);
                            subst_e(val, local_hoisted, outer_hoisted);
                        }
                        crate::parser::SelectArmKind::Default => {}
                    }
                    subst_e(&mut arm.body, local_hoisted, outer_hoisted);
                }
            }
            ExprKind::Block(inner) | ExprKind::TryBlock(inner) | ExprKind::Arena { block: inner, .. } => {
                inline_tmp_iter_chains_block_with(inner, local_hoisted, outer_hoisted);
            }
            ExprKind::With { value, body, .. } => {
                subst_e(value, local_hoisted, outer_hoisted);
                inline_tmp_iter_chains_block_with(body, local_hoisted, outer_hoisted);
            }
            _ => {}
        }
    }
    fn inline_tmp_iter_chains_block_with(
        b: &mut Block,
        mid_hoisted: &mut HashMap<String, Expr>,
        outer_hoisted: &mut HashMap<String, Expr>,
    ) {
        let mut local_hoisted = HashMap::new();
        let stmts = std::mem::take(&mut b.stmts);
        let mut out_stmts = Vec::with_capacity(stmts.len());
        for mut s in stmts {
            let mut keep = true;
            match &mut s {
                Stmt::Let { name, value, .. } => {
                    subst_e(value, &mut local_hoisted, mid_hoisted);
                    if !outer_hoisted.is_empty() {
                        let mut empty = HashMap::new();
                        subst_e(value, &mut empty, outer_hoisted);
                    }
                    if name.starts_with("tmp#") && is_inlineable_iter_tmp(value) {
                        local_hoisted.insert(name.clone(), value.clone());
                        keep = false;
                    }
                }
                Stmt::Var { value, .. } | Stmt::SetVar { value, .. } | Stmt::Expr(value)
                | Stmt::Discard(value) | Stmt::Return(value, _) | Stmt::LetFields { value, .. }
                | Stmt::LetPair { value, .. } | Stmt::Assign { value, .. } => {
                    subst_e(value, &mut local_hoisted, mid_hoisted);
                    if !outer_hoisted.is_empty() {
                        let mut empty = HashMap::new();
                        subst_e(value, &mut empty, outer_hoisted);
                    }
                }
                Stmt::IndexAssign { index, value, .. } => {
                    subst_e(index, &mut local_hoisted, mid_hoisted);
                    subst_e(value, &mut local_hoisted, mid_hoisted);
                    if !outer_hoisted.is_empty() {
                        let mut empty = HashMap::new();
                        subst_e(index, &mut empty, outer_hoisted);
                        subst_e(value, &mut empty, outer_hoisted);
                    }
                }
                Stmt::While { cond, body, .. } => {
                    subst_e(cond, &mut local_hoisted, mid_hoisted);
                    if !outer_hoisted.is_empty() {
                        let mut empty = HashMap::new();
                        subst_e(cond, &mut empty, outer_hoisted);
                    }
                    inline_tmp_iter_chains_block_with(body, &mut local_hoisted, mid_hoisted);
                }
                Stmt::Break(_) | Stmt::Continue(_) => {}
            }
            if keep {
                out_stmts.push(s);
            }
        }
        if let Some(t) = &mut b.tail {
            subst_e(t, &mut local_hoisted, mid_hoisted);
            if !outer_hoisted.is_empty() {
                let mut empty = HashMap::new();
                subst_e(t, &mut empty, outer_hoisted);
            }
        }
        if !local_hoisted.is_empty() {
            for (name, value) in local_hoisted {
                out_stmts.push(Stmt::Let { line: value.line, name, ty: None, value });
            }
        }
        b.stmts = out_stmts;
    }
    let mut empty = HashMap::new();
    inline_tmp_iter_chains_block_with(b, outer_hoisted, &mut empty);
}

impl<'a> FuseCtx<'a> {
    fn fresh(&mut self, prefix: &str) -> String {
        let id = self.next_id;
        self.next_id += 1;
        format!("__it_{}{}", prefix, id)
    }

    fn ex(line: usize, kind: ExprKind) -> Expr {
        Expr { line, kind }
    }

    fn vexpr(line: usize, name: &str) -> Expr {
        Self::ex(line, ExprKind::Var(name.to_string()))
    }

    fn iexpr(line: usize, n: i64) -> Expr {
        Self::ex(line, ExprKind::Int(n, int_site()))
    }

    fn bin(line: usize, op: BinOp, lhs: Expr, rhs: Expr) -> Expr {
        Self::ex(line, ExprKind::Binary { op, lhs: Box::new(lhs), rhs: Box::new(rhs), ty: int_site() })
    }

    fn call_expr(line: usize, name: &str, args: Vec<Expr>) -> Expr {
        Self::ex(line, ExprKind::Call { name: name.to_string(), args, inst: inst_site() })
    }

    fn infer_ty(&self, e: &Expr) -> MTy {
        infer_ty_in(self.cat, &self.vars, e)
    }
}

fn infer_ty_in(cat: &MonoCatalog, vars: &[(String, MTy)], e: &Expr) -> MTy {
    match &e.kind {
        ExprKind::Int(_, site) => match *site.borrow() {
            IntTy::Float => MTy::Float,
            IntTy::Int => MTy::Int,
            IntTy::Int8 => MTy::Width("Int8".to_string()),
            IntTy::Int16 => MTy::Width("Int16".to_string()),
            IntTy::Int32 => MTy::Width("Int32".to_string()),
            IntTy::Int64 => MTy::Width("Int64".to_string()),
            IntTy::UInt8 => MTy::Width("UInt8".to_string()),
            IntTy::UInt16 => MTy::Width("UInt16".to_string()),
            IntTy::UInt32 => MTy::Width("UInt32".to_string()),
            IntTy::UInt64 => MTy::Width("UInt64".to_string()),
        },
        ExprKind::Float(_) => MTy::Float,
        ExprKind::Str(_) => MTy::Str,
        ExprKind::Bool(_) => MTy::Bool,
        ExprKind::Var(n) => vars
            .iter()
            .rev()
            .find(|(vn, _)| vn == n)
            .map(|(_, t)| t.clone())
            .or_else(|| cat.statics.get(n).cloned())
            .unwrap_or(MTy::Unknown),
        ExprKind::VecLit(es) => MTy::Vec(Box::new(es.first().map(|x| infer_ty_in(cat, vars, x)).unwrap_or(MTy::Unknown))),
        ExprKind::StructLit { name, fields } => {
            if name == "Pair" && !cat.structs.contains_key("Pair") {
                let a = fields.iter().find(|(k, _)| k == "first").map(|(_, e)| infer_ty_in(cat, vars, e)).unwrap_or(MTy::Unknown);
                let b = fields.iter().find(|(k, _)| k == "second").map(|(_, e)| infer_ty_in(cat, vars, e)).unwrap_or(MTy::Unknown);
                MTy::Pair(Box::new(a), Box::new(b))
            } else {
                MTy::Named(name.clone())
            }
        }
        ExprKind::NewIn { ty: name, .. } => MTy::Named(name.clone()),
        ExprKind::Variant { ty, name, .. } => {
            if ty == "Ordering" || (ty.is_empty() && matches!(name.as_str(), "Less" | "Equal" | "Greater")) {
                MTy::Named("Ordering".to_string())
            } else if !ty.is_empty() {
                MTy::Named(ty.clone())
            } else {
                MTy::Unknown
            }
        }
        ExprKind::Field { base, name } => match infer_ty_in(cat, vars, base) {
            MTy::Pair(a, b) => if name == "first" { *a } else if name == "second" { *b } else { MTy::Unknown },
            MTy::Named(sn) => cat
                .structs
                .get(&sn)
                .and_then(|fs| fs.iter().find(|(fnm, _)| fnm == name).map(|(_, t)| t.clone()))
                .unwrap_or(MTy::Unknown),
            _ => MTy::Unknown,
        },
        ExprKind::Index { base, .. } => match infer_ty_in(cat, vars, base) {
            MTy::Vec(x) | MTy::Slice(x) => *x,
            _ => MTy::Unknown,
        },
        ExprKind::Binary { op, lhs, .. } => match op {
            BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge | BinOp::And | BinOp::Or => MTy::Bool,
            _ => infer_ty_in(cat, vars, lhs),
        },
        ExprKind::Neg(x, _) | ExprKind::BitNot(x, _) => infer_ty_in(cat, vars, x),
        ExprKind::Not(_) | ExprKind::Is { .. } => MTy::Bool,
        ExprKind::Try(x, _) => match infer_ty_in(cat, vars, x) {
            MTy::Result(_, ok) => *ok,
            MTy::Option(t) => *t,
            _ => MTy::Unknown,
        },
        ExprKind::Call { name, args, .. } => match name.as_str() {
            "__range" => MTy::Iter(Box::new(MTy::Int)),
            "Pair" if args.len() == 2 => MTy::Pair(
                Box::new(infer_ty_in(cat, vars, &args[0])),
                Box::new(infer_ty_in(cat, vars, &args[1])),
            ),
            "Some" if args.len() == 1 => MTy::Option(Box::new(infer_ty_in(cat, vars, &args[0]))),
            "Ok" if args.len() == 1 => MTy::Result(Box::new(MTy::Unknown), Box::new(infer_ty_in(cat, vars, &args[0]))),
            "None" => MTy::Option(Box::new(MTy::Unknown)),
            "Err" if args.len() == 1 => MTy::Result(Box::new(infer_ty_in(cat, vars, &args[0])), Box::new(MTy::Unknown)),
            "vec_new" => MTy::Vec(Box::new(MTy::Unknown)),
            "vec_fill" if args.len() == 2 => MTy::Vec(Box::new(infer_ty_in(cat, vars, &args[1]))),
            "__arvec_new_in" => MTy::Vec(Box::new(MTy::Unknown)),
            "__arvec_fill_in" if args.len() == 3 => MTy::Vec(Box::new(infer_ty_in(cat, vars, &args[2]))),
            "bytes_new" | "bytes_with_cap" | "bytes_new_in" | "bytes_from_str" => MTy::Bytes,
            "slice" if !args.is_empty() => match infer_ty_in(cat, vars, &args[0]) {
                MTy::Vec(el) | MTy::Slice(el) => MTy::Vec(el),
                _ => MTy::Bytes,
            },
            "vec_len" | "bytes_len" | "widen" | "to_int" | "len" | "parse_int" | "bytes_get_be" => MTy::Int,
            "bytes_get" | "bytes_get_i8" | "bytes_get_i16" | "bytes_get_i32" | "bytes_get_i64"
            | "bytes_get_u16" | "bytes_get_u32" | "bytes_get_u64" => MTy::Width(
                match name.as_str() {
                    "bytes_get_i8" => "Int8",
                    "bytes_get_i16" => "Int16",
                    "bytes_get_i32" => "Int32",
                    "bytes_get_i64" => "Int64",
                    "bytes_get_u16" => "UInt16",
                    "bytes_get_u32" => "UInt32",
                    "bytes_get_u64" => "UInt64",
                    _ => "UInt8",
                }
                .to_string(),
            ),
            "float" | "parse_float" | "sqrt" | "floor" | "ceil" | "round" | "abs" => MTy::Float,
            "str_from_bytes" => MTy::Result(Box::new(MTy::Named("IoError".to_string())), Box::new(MTy::Str)),
            "int_str" => MTy::Str,
            "own" if args.len() == 1 => infer_ty_in(cat, vars, &args[0]),
            _ => {
                if let Some((_, MTy::FnRet(r))) = vars.iter().rev().find(|(vn, _)| vn == name) {
                    (**r).clone()
                } else {
                    cat.fn_sigs.get(name.as_str()).map(|(_, r)| r.clone()).unwrap_or(MTy::Unknown)
                }
            }
        },
        ExprKind::Method { recv, name, args, site } => {
            if let Some(fname) = site.borrow().as_ref() {
                if let Some((_, r)) = cat.fn_sigs.get(fname.as_str()) {
                    return r.clone();
                }
            }
            let rty = infer_ty_in(cat, vars, recv);
            match (rty, name.as_str()) {
                (MTy::Map(_, v), "get") => MTy::Option(v),
                (MTy::Map(_, v), "get_or") => *v,
                (MTy::Map(..), "has") => MTy::Bool,
                (MTy::Map(..), "len") => MTy::Int,
                (MTy::Map(k, _), "keys") => MTy::Iter(k),
                (MTy::Map(_, v), "values") => MTy::Iter(v),
                (MTy::Map(k, v), "entries") => MTy::Iter(Box::new(MTy::Pair(k, v))),
                (MTy::Vec(_) | MTy::Slice(_) | MTy::Bytes, "len") => MTy::Int,
                (r, _) => {
                    let (el, pair2) = iter_ty_parts_in(cat, &r);
                    match name.as_str() {
                        "iter" | "into_iter" => match pair2 {
                            Some((a, b)) => MTy::Iter2(Box::new(a), Box::new(b)),
                            None => MTy::Iter(Box::new(el)),
                        },
                        "map" => MTy::Iter(Box::new(infer_cb_ret_in(
                            cat,
                            vars,
                            &args[0],
                            &match pair2 {
                                Some((a, b)) => vec![a, b],
                                None => vec![el],
                            },
                        ))),
                        "filter" | "take" | "take_while" | "skip" | "skip_while" | "step_by" | "inspect" | "chain" => match pair2 {
                            Some((a, b)) => MTy::Iter2(Box::new(a), Box::new(b)),
                            None => MTy::Iter(Box::new(el)),
                        },
                        "filter_map" => {
                            let opt = infer_cb_ret_in(
                                cat,
                                vars,
                                &args[0],
                                &match pair2 {
                                    Some((a, b)) => vec![a, b],
                                    None => vec![el],
                                },
                            );
                            let inner = match opt {
                                MTy::Option(x) => *x,
                                _ => MTy::Unknown,
                            };
                            MTy::Iter(Box::new(inner))
                        }
                        "flat_map" => {
                            let ret = infer_cb_ret_in(
                                cat,
                                vars,
                                &args[0],
                                &match pair2 {
                                    Some((a, b)) => vec![a, b],
                                    None => vec![el],
                                },
                            );
                            let (inner, _) = iter_ty_parts_in(cat, &ret);
                            MTy::Iter(Box::new(inner))
                        }
                        "flatten" => {
                            let (inner, _) = iter_ty_parts_in(cat, &el);
                            MTy::Iter(Box::new(inner))
                        }
                        "scan" => {
                            let st = infer_ty_in(cat, vars, &args[0]);
                            let opt = infer_cb_ret_in(cat, vars, &args[1], &[st, el]);
                            let inner = match opt {
                                MTy::Option(x) => *x,
                                _ => MTy::Unknown,
                            };
                            MTy::Iter(Box::new(inner))
                        }
                        "enumerate" => MTy::Iter2(Box::new(MTy::Int), Box::new(el)),
                        "zip" => {
                            let (bel, _) = iter_ty_parts_in(cat, &infer_ty_in(cat, vars, &args[0]));
                            MTy::Iter2(Box::new(el), Box::new(bel))
                        }
                        "chunks" | "windows" => MTy::Iter(Box::new(if matches!(r, MTy::Bytes) { MTy::Bytes } else { MTy::Slice(Box::new(el)) })),
                        "fold" => infer_ty_in(cat, vars, &args[0]),
                        "try_fold" | "try_fold_ctx" => {
                            let acc = infer_ty_in(cat, vars, &args[0]);
                            let cb = if name == "try_fold" { &args[1] } else { &args[2] };
                            let p = match pair2 {
                                Some((a, b)) => {
                                    if name == "try_fold" {
                                        vec![acc.clone(), a, b]
                                    } else {
                                        vec![infer_ty_in(cat, vars, &args[1]), acc.clone(), a, b]
                                    }
                                }
                                None => {
                                    if name == "try_fold" {
                                        vec![acc.clone(), el]
                                    } else {
                                        vec![infer_ty_in(cat, vars, &args[1]), acc.clone(), el]
                                    }
                                }
                            };
                            match infer_cb_ret_in(cat, vars, cb, &p) {
                                MTy::Result(er, _) => MTy::Result(er, Box::new(acc)),
                                _ => MTy::Result(Box::new(MTy::Unknown), Box::new(acc)),
                            }
                        }
                        "try_reduce" => match infer_cb_ret_in(cat, vars, &args[0], &[el.clone(), el.clone()]) {
                            MTy::Result(er, _) => MTy::Result(er, Box::new(MTy::Option(Box::new(el)))),
                            _ => MTy::Result(Box::new(MTy::Unknown), Box::new(MTy::Option(Box::new(el)))),
                        },
                        "try_for_each" => {
                            let p = match pair2 {
                                Some((a, b)) => vec![a, b],
                                None => vec![el],
                            };
                            match infer_cb_ret_in(cat, vars, &args[0], &p) {
                                MTy::Result(er, _) => MTy::Result(er, Box::new(MTy::Unit)),
                                _ => MTy::Result(Box::new(MTy::Unknown), Box::new(MTy::Unit)),
                            }
                        }
                        "reduce" | "min" | "max" | "min_by_key" | "max_by_key" => MTy::Option(Box::new(el)),
                        "find" => match pair2 {
                            Some((a, b)) => MTy::Option(Box::new(MTy::Pair(Box::new(a), Box::new(b)))),
                            None => MTy::Option(Box::new(el)),
                        },
                        "find_map" => infer_cb_ret_in(
                            cat,
                            vars,
                            &args[0],
                            &match pair2 {
                                Some((a, b)) => vec![a, b],
                                None => vec![el],
                            },
                        ),
                        "for_each" => MTy::Unit,
                        "count" => MTy::Int,
                        "sum" | "product" => el,
                        "any" | "all" => MTy::Bool,
                        "position" => MTy::Option(Box::new(MTy::Int)),
                        "partition" => MTy::Pair(Box::new(MTy::Vec(Box::new(el.clone()))), Box::new(MTy::Vec(Box::new(el)))),
                        "group_by" => {
                            let k = infer_cb_ret_in(cat, vars, &args[0], &[el.clone()]);
                            MTy::Map(Box::new(k), Box::new(MTy::Vec(Box::new(el))))
                        }
                        "count_by" => {
                            let k = infer_cb_ret_in(cat, vars, &args[0], &[el]);
                            MTy::Map(Box::new(k), Box::new(MTy::Int))
                        }
                        "index_by" => {
                            let k = infer_cb_ret_in(cat, vars, &args[0], &[el.clone()]);
                            MTy::Map(Box::new(k), Box::new(el))
                        }
                        "to_map" if args.is_empty() => match pair2 {
                            Some((k, v)) => MTy::Map(Box::new(k), Box::new(v)),
                            None => match el {
                                MTy::Pair(k, v) => MTy::Map(k, v),
                                _ => MTy::Unknown,
                            },
                        },
                        "to_map" => match infer_cb_ret_in(cat, vars, &args[0], &[el]) {
                            MTy::Pair(k, v) => MTy::Map(k, v),
                            _ => MTy::Unknown,
                        },
                        "sort_by" | "sort_by_key" | "to_vec" | "collect_in" => match pair2 {
                            Some((a, b)) => MTy::Vec(Box::new(MTy::Pair(Box::new(a), Box::new(b)))),
                            None => MTy::Vec(Box::new(el)),
                        },
                        _ => MTy::Unknown,
                    }
                }
            }
        }
        ExprKind::If { then, els, .. } => {
            let t1 = infer_block_ty_in(cat, vars, then);
            match els.as_ref().map(|b| infer_block_ty_in(cat, vars, b)) {
                Some(t2) => merge_mty(t1, t2),
                None => if t1 != MTy::Unknown { t1 } else { MTy::Unit },
            }
        }
        ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => infer_block_ty_in(cat, vars, b),
        ExprKind::Match { scrut, arms } => {
            let sty = infer_ty_in(cat, vars, scrut);
            let mut acc = MTy::Unknown;
            for arm in arms {
                let mut local = vars.to_vec();
                bind_pat_vars_in(cat, &mut local, &arm.pat, &sty);
                let t = infer_ty_in(cat, &local, &arm.body);
                acc = merge_mty(acc, t);
            }
            acc
        }
        _ => MTy::Unknown,
    }
}

fn merge_mty(a: MTy, b: MTy) -> MTy {
    match (a, b) {
        (MTy::Unknown, x) | (x, MTy::Unknown) => x,
        (MTy::Option(x), MTy::Option(y)) => MTy::Option(Box::new(merge_mty(*x, *y))),
        (MTy::Result(e1, v1), MTy::Result(e2, v2)) => MTy::Result(Box::new(merge_mty(*e1, *e2)), Box::new(merge_mty(*v1, *v2))),
        (MTy::Vec(x), MTy::Vec(y)) => MTy::Vec(Box::new(merge_mty(*x, *y))),
        (MTy::Pair(a1, b1), MTy::Pair(a2, b2)) => MTy::Pair(Box::new(merge_mty(*a1, *a2)), Box::new(merge_mty(*b1, *b2))),
        (x, _) => x,
    }
}

fn infer_block_ty_in(cat: &MonoCatalog, outer: &[(String, MTy)], b: &Block) -> MTy {
    let mut vars = outer.to_vec();
    for s in &b.stmts {
        match s {
            Stmt::Let { name, ty, value, .. } | Stmt::Var { name, ty, value, .. } => {
                let t = ty
                    .as_ref()
                    .map(MTy::from_ast)
                    .filter(|t| *t != MTy::Unknown)
                    .unwrap_or_else(|| infer_ty_in(cat, &vars, value));
                vars.push((name.clone(), t));
            }
            Stmt::LetFields { ty, fields, value, .. } => {
                let vt = infer_ty_in(cat, &vars, value);
                if ty == "Pair" {
                    if let MTy::Pair(a, b) = vt {
                        for f in fields {
                            vars.push((f.clone(), if f == "first" { (*a).clone() } else { (*b).clone() }));
                        }
                        continue;
                    }
                }
                for f in fields {
                    let ft = cat
                        .structs
                        .get(ty.as_str())
                        .and_then(|fs| fs.iter().find(|(n, _)| n == f).map(|(_, t)| t.clone()))
                        .unwrap_or(MTy::Unknown);
                    vars.push((f.clone(), ft));
                }
            }
            _ => {}
        }
    }
    b.tail.as_deref().map_or(MTy::Unit, |t| infer_ty_in(cat, &vars, t))
}

fn bind_pat_vars_in(cat: &MonoCatalog, vars: &mut Vec<(String, MTy)>, p: &Pat, sty: &MTy) {
    match p {
        Pat::Bind(n) => vars.push((n.clone(), sty.clone())),
        Pat::Variant { ty, name, binds } => {
            if name == "Some" {
                let inner = match sty {
                    MTy::Option(x) => (**x).clone(),
                    _ => MTy::Unknown,
                };
                if let Some(b) = binds.first() {
                    if b != "_" {
                        vars.push((b.clone(), inner));
                    }
                }
            } else if name == "Ok" || name == "Err" {
                let inner = match sty {
                    MTy::Result(e, ok) => if name == "Ok" { (**ok).clone() } else { (**e).clone() },
                    _ => MTy::Unknown,
                };
                if let Some(b) = binds.first() {
                    if b != "_" {
                        vars.push((b.clone(), inner));
                    }
                }
            } else {
                let ename = if ty.is_empty() {
                    match sty {
                        MTy::Named(n) => n.as_str(),
                        _ => "",
                    }
                } else {
                    ty.as_str()
                };
                if let Some(vs) = cat.enums.get(ename) {
                    if let Some((_, pts)) = vs.iter().find(|(vn, _)| vn == name) {
                        for (b, pt) in binds.iter().zip(pts) {
                            if b != "_" {
                                vars.push((b.clone(), pt.clone()));
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

fn iter_ty_parts_in(cat: &MonoCatalog, rty: &MTy) -> (MTy, Option<(MTy, MTy)>) {
    match rty {
        MTy::Iter(el) => ((**el).clone(), None),
        MTy::Iter2(a, b) => ((**b).clone(), Some(((**a).clone(), (**b).clone()))),
        MTy::Vec(el) | MTy::Slice(el) => ((**el).clone(), None),
        MTy::Bytes => (MTy::Int, None),
        MTy::Option(el) => ((**el).clone(), None),
        MTy::Result(_, ok) => ((**ok).clone(), None),
        MTy::Map(k, v) => (MTy::Pair(k.clone(), v.clone()), None),
        MTy::Named(n) => {
            if let Some((_, _, el)) = cat.seq_impls.get(n) {
                (el.clone(), None)
            } else {
                (MTy::Unknown, None)
            }
        }
        _ => (MTy::Unknown, None),
    }
}

fn infer_cb_err_from_block(cat: &MonoCatalog, vars: &[(String, MTy)], b: &Block) -> MTy {
    fn from_expr(cat: &MonoCatalog, vars: &[(String, MTy)], e: &Expr) -> MTy {
        match &e.kind {
            ExprKind::Try(inner, _) => {
                if let MTy::Result(er, _) = infer_ty_in(cat, vars, inner) {
                    if *er != MTy::Unknown {
                        return *er;
                    }
                }
                from_expr(cat, vars, inner)
            }
            ExprKind::Call { name, args, .. } if name == "Err" && args.len() == 1 => {
                let et = infer_ty_in(cat, vars, &args[0]);
                if et != MTy::Unknown {
                    return et;
                }
                from_expr(cat, vars, &args[0])
            }
            ExprKind::Call { name, .. } if name.starts_with("__lam#") => MTy::Unknown,
            ExprKind::Call { args, .. }
            | ExprKind::Spawn { args, .. }
            | ExprKind::Variant { args, .. }
            | ExprKind::StaticCall { args, .. }
            | ExprKind::VecLit(args) => {
                for a in args {
                    let r = from_expr(cat, vars, a);
                    if r != MTy::Unknown {
                        return r;
                    }
                }
                MTy::Unknown
            }
            ExprKind::Method { recv, args, .. } => {
                let r = from_expr(cat, vars, recv);
                if r != MTy::Unknown {
                    return r;
                }
                for a in args {
                    let r = from_expr(cat, vars, a);
                    if r != MTy::Unknown {
                        return r;
                    }
                }
                MTy::Unknown
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                let r = from_expr(cat, vars, lhs);
                if r != MTy::Unknown { r } else { from_expr(cat, vars, rhs) }
            }
            ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Field { base: x, .. } => {
                from_expr(cat, vars, x)
            }
            ExprKind::Index { base, index } => {
                let r = from_expr(cat, vars, base);
                if r != MTy::Unknown { r } else { from_expr(cat, vars, index) }
            }
            ExprKind::If { cond, then, els } => {
                let r = from_expr(cat, vars, cond);
                if r != MTy::Unknown {
                    return r;
                }
                let r = infer_cb_err_from_block(cat, vars, then);
                if r != MTy::Unknown {
                    return r;
                }
                els.as_ref().map_or(MTy::Unknown, |el| infer_cb_err_from_block(cat, vars, el))
            }
            ExprKind::Match { scrut, arms } => {
                let r = from_expr(cat, vars, scrut);
                if r != MTy::Unknown {
                    return r;
                }
                for a in arms {
                    let r = from_expr(cat, vars, &a.body);
                    if r != MTy::Unknown {
                        return r;
                    }
                }
                MTy::Unknown
            }
            ExprKind::Block(inner) | ExprKind::Arena { block: inner, .. } => infer_cb_err_from_block(cat, vars, inner),
            _ => MTy::Unknown,
        }
    }
    let mut local_vars = vars.to_vec();
    for s in &b.stmts {
        match s {
            Stmt::Let { name, ty, value, .. } | Stmt::Var { name, ty, value, .. } => {
                let r = from_expr(cat, &local_vars, value);
                if r != MTy::Unknown {
                    return r;
                }
                let vt = ty
                    .as_ref()
                    .map(MTy::from_ast)
                    .filter(|t| *t != MTy::Unknown)
                    .unwrap_or_else(|| infer_ty_in(cat, &local_vars, value));
                local_vars.push((name.clone(), vt));
            }
            Stmt::SetVar { value, .. }
            | Stmt::Assign { value, .. }
            | Stmt::Expr(value)
            | Stmt::Discard(value)
            | Stmt::Return(value, _) => {
                let r = from_expr(cat, &local_vars, value);
                if r != MTy::Unknown {
                    return r;
                }
            }
            Stmt::IndexAssign { index, value, .. } => {
                let r = from_expr(cat, &local_vars, index);
                if r != MTy::Unknown {
                    return r;
                }
                let r = from_expr(cat, &local_vars, value);
                if r != MTy::Unknown {
                    return r;
                }
            }
            Stmt::While { cond, body, .. } => {
                let r = from_expr(cat, &local_vars, cond);
                if r != MTy::Unknown {
                    return r;
                }
                let r = infer_cb_err_from_block(cat, &local_vars, body);
                if r != MTy::Unknown {
                    return r;
                }
            }
            _ => {}
        }
    }
    b.tail.as_deref().map_or(MTy::Unknown, |t| from_expr(cat, &local_vars, t))
}

fn infer_cb_ret_in(cat: &MonoCatalog, outer: &[(String, MTy)], cb: &Expr, param_tys: &[MTy]) -> MTy {
    match &cb.kind {
        ExprKind::Call { name, args, inst } if name.starts_with("__lam#") => {
            let mut body_vars = outer.to_vec();
            let mut body_b_opt = None;
            if let Some(Expr { kind: ExprKind::Block(b), .. }) = args.first() {
                let mut pi = 0usize;
                let mut body_b = Block { stmts: Vec::new(), tail: b.tail.clone() };
                for s in &b.stmts {
                    if let Stmt::Let { name, ty, value, .. } = s {
                        if matches!(&value.kind, ExprKind::Call { name: c, .. } if c.starts_with("__lam_param#")) {
                            let pt = param_tys
                                .get(pi)
                                .cloned()
                                .filter(|t| *t != MTy::Unknown)
                                .or_else(|| ty.as_ref().map(MTy::from_ast))
                                .unwrap_or(MTy::Unknown);
                            pi += 1;
                            body_vars.push((name.clone(), pt));
                            continue;
                        }
                    }
                    body_b.stmts.push(s.clone());
                }
                body_b_opt = Some(body_b);
            }
            if let Some(meta) = inst.borrow().as_ref() {
                if let Some(ft) = meta.first().filter(|t| t.name == "fn" && !t.args.is_empty()) {
                    if let Some(r) = ft.args.last() {
                        let mr = MTy::from_ast(r);
                        if let MTy::Result(ref er, ref ok) = mr {
                            if **er != MTy::Unknown && **er != MTy::Int {
                                return mr;
                            }
                            let inferred_err = body_b_opt
                                .as_ref()
                                .map_or(MTy::Unknown, |bb| infer_cb_err_from_block(cat, &body_vars, bb));
                            return MTy::Result(Box::new(inferred_err), ok.clone());
                        } else if mr != MTy::Unknown {
                            return mr;
                        }
                    }
                }
            }
            if let Some(body_b) = body_b_opt {
                let res = infer_block_ty_in(cat, &body_vars, &body_b);
                if let MTy::Result(er, ok) = &res {
                    if **er == MTy::Unknown || **er == MTy::Int {
                        let inferred_err = infer_cb_err_from_block(cat, &body_vars, &body_b);
                        return MTy::Result(Box::new(inferred_err), ok.clone());
                    }
                } else if res == MTy::Unknown {
                    let inferred_err = infer_cb_err_from_block(cat, &body_vars, &body_b);
                    if inferred_err != MTy::Unknown {
                        return MTy::Result(Box::new(inferred_err), Box::new(MTy::Unknown));
                    }
                }
                return res;
            }
            MTy::Unknown
        }
        ExprKind::Var(fn_name) => cat
            .fn_sigs
            .get(fn_name.as_str())
            .map(|(_, r)| r.clone())
            .unwrap_or(MTy::Unknown),
        _ => MTy::Unknown,
    }
}

fn expr_contains_break(b: &Block) -> bool {
    fn in_e(e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => expr_contains_break(b),
            ExprKind::If { cond, then, els } => in_e(cond) || expr_contains_break(then) || els.as_ref().is_some_and(expr_contains_break),
            ExprKind::Match { scrut, arms } => in_e(scrut) || arms.iter().any(|a| in_e(&a.body)),
            ExprKind::With { value, body, .. } => in_e(value) || expr_contains_break(body),
            _ => false,
        }
    }
    b.stmts.iter().any(|s| match s {
        Stmt::Break(_) => true,
        Stmt::While { .. } => false,
        Stmt::Let { value, .. } | Stmt::Var { value, .. } | Stmt::SetVar { value, .. }
        | Stmt::Expr(value) | Stmt::Discard(value) | Stmt::Return(value, _) | Stmt::Assign { value, .. } => in_e(value),
        Stmt::IndexAssign { index, value, .. } => in_e(index) || in_e(value),
        _ => false,
    }) || b.tail.as_deref().is_some_and(in_e)
}

fn rewrite_break_set_done(b: &mut Block, done_var: &str) {
    fn rw_e(e: &mut Expr, done_var: &str) {
        match &mut e.kind {
            ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => rewrite_break_set_done(b, done_var),
            ExprKind::If { cond, then, els } => {
                rw_e(cond, done_var);
                rewrite_break_set_done(then, done_var);
                if let Some(el) = els {
                    rewrite_break_set_done(el, done_var);
                }
            }
            ExprKind::Match { scrut, arms } => {
                rw_e(scrut, done_var);
                for a in arms {
                    rw_e(&mut a.body, done_var);
                }
            }
            ExprKind::With { value, body, .. } => {
                rw_e(value, done_var);
                rewrite_break_set_done(body, done_var);
            }
            _ => {}
        }
    }
    let mut out = Vec::with_capacity(b.stmts.len());
    for mut s in std::mem::take(&mut b.stmts) {
        match &mut s {
            Stmt::Break(line) => {
                out.push(Stmt::SetVar {
                    name: done_var.to_string(),
                    value: Expr { line: *line, kind: ExprKind::Bool(true) },
                    line: *line,
                });
                out.push(Stmt::Break(*line));
                continue;
            }
            Stmt::While { .. } => {}
            Stmt::Let { value, .. } | Stmt::Var { value, .. } | Stmt::SetVar { value, .. }
            | Stmt::Expr(value) | Stmt::Discard(value) | Stmt::Return(value, _) | Stmt::Assign { value, .. } => rw_e(value, done_var),
            Stmt::IndexAssign { index, value, .. } => {
                rw_e(index, done_var);
                rw_e(value, done_var);
            }
            _ => {}
        }
        out.push(s);
    }
    if let Some(t) = &mut b.tail {
        rw_e(t, done_var);
    }
    b.stmts = out;
}

impl<'a> FuseCtx<'a> {
    fn inline_callable(
        &mut self,
        cb: &Expr,
        args: &[Expr],
        slice_views: &[Option<SliceView>],
        var_param_names: &[Option<String>],
        wrap_try_block: bool,
        line: usize,
    ) -> Expr {
        match &cb.kind {
            ExprKind::Call { name, args: lam_args, .. } if name.starts_with("__lam#") => {
                let Some(Expr { kind: ExprKind::Block(b), .. }) = lam_args.first() else {
                    return Self::ex(line, ExprKind::Block(Block { stmts: vec![], tail: None }));
                };
                let mut params = Vec::new();
                let mut body_stmts = Vec::new();
                for s in &b.stmts {
                    if let Stmt::Let { name: pn, value, .. } = s {
                        if matches!(&value.kind, ExprKind::Call { name: c, .. } if c.starts_with("__lam_param#")) {
                            params.push(pn.clone());
                            continue;
                        }
                    }
                    body_stmts.push(s.clone());
                }
                let mut pre_stmts = Vec::new();
                let mut param_map: HashMap<String, Expr> = HashMap::new();
                let mut var_renames: HashMap<String, String> = HashMap::new();
                let mut sv_map: HashMap<String, SliceView> = HashMap::new();

                for (i, pn) in params.into_iter().enumerate() {
                    if let Some(Some(sv)) = slice_views.get(i) {
                        sv_map.insert(pn, sv.clone());
                        continue;
                    }
                    if let Some(Some(vp)) = var_param_names.get(i) {
                        var_renames.insert(pn, vp.clone());
                        continue;
                    }
                    if let Some(arg) = args.get(i) {
                        if matches!(&arg.kind, ExprKind::Var(vn) if vn.starts_with("__it_")) {
                            param_map.insert(pn, arg.clone());
                        } else {
                            let tmp = self.fresh("p");
                            pre_stmts.push(Stmt::Let { name: tmp.clone(), ty: None, value: arg.clone(), line });
                            param_map.insert(pn, Self::vexpr(line, &tmp));
                        }
                    }
                }

                let mut body = Block { stmts: body_stmts, tail: b.tail.clone() };
                self.alpha_rename_block(&mut body, &param_map, &mut var_renames, &sv_map);
                pre_stmts.extend(body.stmts);
                let out_b = Block { stmts: pre_stmts, tail: body.tail };
                if wrap_try_block {
                    Self::ex(line, ExprKind::TryBlock(out_b))
                } else {
                    Self::ex(line, ExprKind::Block(out_b))
                }
            }
            ExprKind::Var(fn_name) => Self::call_expr(line, fn_name, args.to_vec()),
            _ => Self::ex(line, ExprKind::Block(Block { stmts: vec![], tail: None })),
        }
    }

    fn alpha_rename_block(
        &mut self,
        b: &mut Block,
        param_map: &HashMap<String, Expr>,
        ren: &mut HashMap<String, String>,
        sv_map: &HashMap<String, SliceView>,
    ) {
        let mut added = Vec::new();
        for s in &mut b.stmts {
            match s {
                Stmt::Let { name, value, .. } | Stmt::Var { name, value, .. } => {
                    self.alpha_rename_expr(value, param_map, ren, sv_map);
                    let fresh = self.fresh("loc");
                    let prev = ren.insert(name.clone(), fresh.clone());
                    added.push((name.clone(), prev));
                    *name = fresh;
                }
                Stmt::LetFields { fields, value, .. } => {
                    self.alpha_rename_expr(value, param_map, ren, sv_map);
                    for f in fields {
                        let fresh = self.fresh("loc");
                        let prev = ren.insert(f.clone(), fresh.clone());
                        added.push((f.clone(), prev));
                        *f = fresh;
                    }
                }
                Stmt::LetPair { tx, rx, value, .. } => {
                    self.alpha_rename_expr(value, param_map, ren, sv_map);
                    for n in [tx, rx] {
                        if n != "_" {
                            let fresh = self.fresh("loc");
                            let prev = ren.insert(n.clone(), fresh.clone());
                            added.push((n.clone(), prev));
                            *n = fresh;
                        }
                    }
                }
                Stmt::SetVar { name, value, .. } | Stmt::Assign { base: name, value, .. } => {
                    self.alpha_rename_expr(value, param_map, ren, sv_map);
                    if let Some(r) = ren.get(name) {
                        *name = r.clone();
                    }
                }
                Stmt::IndexAssign { base, index, value, .. } => {
                    self.alpha_rename_expr(index, param_map, ren, sv_map);
                    self.alpha_rename_expr(value, param_map, ren, sv_map);
                    if let Some(r) = ren.get(base) {
                        *base = r.clone();
                    }
                }
                Stmt::While { cond, body, .. } => {
                    self.alpha_rename_expr(cond, param_map, ren, sv_map);
                    self.alpha_rename_block(body, param_map, ren, sv_map);
                }
                Stmt::Expr(e) | Stmt::Discard(e) | Stmt::Return(e, _) => {
                    self.alpha_rename_expr(e, param_map, ren, sv_map);
                }
                Stmt::Break(_) | Stmt::Continue(_) => {}
            }
        }
        if let Some(t) = &mut b.tail {
            self.alpha_rename_expr(t, param_map, ren, sv_map);
        }
        for (orig, prev) in added.into_iter().rev() {
            match prev {
                Some(p) => {
                    ren.insert(orig, p);
                }
                None => {
                    ren.remove(&orig);
                }
            }
        }
    }

    fn alpha_rename_pat(&mut self, p: &mut Pat, ren: &mut HashMap<String, String>, saved: &mut Vec<(String, Option<String>)>) {
        match p {
            Pat::Bind(n) if n != "_" => {
                let fresh = self.fresh("loc");
                let prev = ren.insert(n.clone(), fresh.clone());
                saved.push((n.clone(), prev));
                *n = fresh;
            }
            Pat::Variant { binds, .. } => {
                for b in binds {
                    if b != "_" {
                        let fresh = self.fresh("loc");
                        let prev = ren.insert(b.clone(), fresh.clone());
                        saved.push((b.clone(), prev));
                        *b = fresh;
                    }
                }
            }
            Pat::Nest { subs, .. } | Pat::Or(subs) => {
                for s in subs {
                    self.alpha_rename_pat(s, ren, saved);
                }
            }
            _ => {}
        }
    }

    fn alpha_rename_expr(
        &mut self,
        e: &mut Expr,
        param_map: &HashMap<String, Expr>,
        ren: &mut HashMap<String, String>,
        sv_map: &HashMap<String, SliceView>,
    ) {
        let line = e.line;
        if !sv_map.is_empty() {
            match &mut e.kind {
                ExprKind::Method { recv, name, args, .. } if name == "len" && args.is_empty() => {
                    if let ExprKind::Var(vn) = &recv.kind {
                        if !ren.contains_key(vn) {
                            if let Some(sv) = sv_map.get(vn) {
                                *e = Self::vexpr(line, &sv.len_var);
                                return;
                            }
                        }
                    }
                }
                ExprKind::Call { name, args, .. } if (name == "vec_len" || name == "bytes_len") && args.len() == 1 => {
                    if let ExprKind::Var(vn) = &args[0].kind {
                        if !ren.contains_key(vn) {
                            if let Some(sv) = sv_map.get(vn) {
                                *e = Self::vexpr(line, &sv.len_var);
                                return;
                            }
                        }
                    }
                }
                ExprKind::Index { base, index } => {
                    if let ExprKind::Var(vn) = &base.kind {
                        if !ren.contains_key(vn) {
                            if let Some(sv) = sv_map.get(vn).cloned() {
                                self.alpha_rename_expr(index, param_map, ren, sv_map);
                                let idx_expr = Self::bin(line, BinOp::Add, Self::vexpr(line, &sv.off_var), (**index).clone());
                                if sv.is_bytes {
                                    *e = Self::call_expr(line, "widen", vec![Self::call_expr(line, "bytes_get", vec![sv.src, idx_expr])]);
                                } else {
                                    *e = Self::ex(line, ExprKind::Index { base: Box::new(sv.src), index: Box::new(idx_expr) });
                                }
                                return;
                            }
                        }
                    }
                }
                ExprKind::Call { name, args, .. } if name == "bytes_get" && args.len() == 2 => {
                    if let ExprKind::Var(vn) = &args[0].kind {
                        if !ren.contains_key(vn) {
                            if let Some(sv) = sv_map.get(vn).cloned() {
                                let mut idx = args[1].clone();
                                self.alpha_rename_expr(&mut idx, param_map, ren, sv_map);
                                let idx_expr = Self::bin(line, BinOp::Add, Self::vexpr(line, &sv.off_var), idx);
                                *e = Self::call_expr(line, "bytes_get", vec![sv.src, idx_expr]);
                                return;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        match &mut e.kind {
            ExprKind::Var(n) => {
                if let Some(r) = ren.get(n) {
                    *n = r.clone();
                } else if let Some(rep) = param_map.get(n) {
                    *e = rep.clone();
                }
            }
            ExprKind::Call { args, .. } | ExprKind::Spawn { args, .. } | ExprKind::Variant { args, .. }
            | ExprKind::StaticCall { args, .. } | ExprKind::VecLit(args) => {
                for a in args {
                    self.alpha_rename_expr(a, param_map, ren, sv_map);
                }
            }
            ExprKind::Method { recv, args, .. } => {
                self.alpha_rename_expr(recv, param_map, ren, sv_map);
                for a in args {
                    self.alpha_rename_expr(a, param_map, ren, sv_map);
                }
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                self.alpha_rename_expr(lhs, param_map, ren, sv_map);
                self.alpha_rename_expr(rhs, param_map, ren, sv_map);
            }
            ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _)
            | ExprKind::Decode { arg: x, .. } | ExprKind::Field { base: x, .. } => {
                self.alpha_rename_expr(x, param_map, ren, sv_map);
            }
            ExprKind::Index { base, index } => {
                self.alpha_rename_expr(base, param_map, ren, sv_map);
                self.alpha_rename_expr(index, param_map, ren, sv_map);
            }
            ExprKind::Is { scrut, .. } => self.alpha_rename_expr(scrut, param_map, ren, sv_map),
            ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => {
                for (_, fe) in fields {
                    self.alpha_rename_expr(fe, param_map, ren, sv_map);
                }
            }
            ExprKind::If { cond, then, els } => {
                self.alpha_rename_expr(cond, param_map, ren, sv_map);
                self.alpha_rename_block(then, param_map, ren, sv_map);
                if let Some(el) = els {
                    self.alpha_rename_block(el, param_map, ren, sv_map);
                }
            }
            ExprKind::Match { scrut, arms } => {
                self.alpha_rename_expr(scrut, param_map, ren, sv_map);
                for arm in arms {
                    let mut saved = Vec::new();
                    self.alpha_rename_pat(&mut arm.pat, ren, &mut saved);
                    self.alpha_rename_expr(&mut arm.body, param_map, ren, sv_map);
                    for (orig, prev) in saved.into_iter().rev() {
                        match prev {
                            Some(p) => {
                                ren.insert(orig, p);
                            }
                            None => {
                                ren.remove(&orig);
                            }
                        }
                    }
                }
            }
            ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => {
                self.alpha_rename_block(b, param_map, ren, sv_map);
            }
            ExprKind::With { name, value, body, .. } => {
                self.alpha_rename_expr(value, param_map, ren, sv_map);
                let fresh = self.fresh("loc");
                let prev = ren.insert(name.clone(), fresh.clone());
                *name = fresh;
                self.alpha_rename_block(body, param_map, ren, sv_map);
                match prev {
                    Some(p) => {
                        ren.insert(name.clone(), p);
                    }
                    None => {
                        ren.remove(name);
                    }
                }
            }
            _ => {}
        }
    }

    fn extract_pipeline(&mut self, e: &Expr) -> Option<Pipeline> {
        match &e.kind {
            ExprKind::Block(b) if b.stmts.is_empty() => b.tail.as_deref().and_then(|t| self.extract_pipeline(t)),
            ExprKind::Call { name, args, .. } if name == "__range" && args.len() == 2 => {
                Some(Pipeline::Single {
                    src: IterSrc::Range { lo: args[0].clone(), hi: args[1].clone() },
                    stages: Vec::new(),
                    elem_ty: MTy::Int,
                    is_pair2: None,
                })
            }
            ExprKind::Method { recv, name, args, .. } => {
                if name == "keys" && args.is_empty() {
                    if let Some((k, v)) = self.resolve_map_ty(recv) {
                        return Some(Pipeline::Single {
                            src: IterSrc::MapKeys { map: (**recv).clone(), k_ty: k.clone(), v_ty: v },
                            stages: Vec::new(),
                            elem_ty: k,
                            is_pair2: None,
                        });
                    }
                }
                if name == "values" && args.is_empty() {
                    if let Some((k, v)) = self.resolve_map_ty(recv) {
                        return Some(Pipeline::Single {
                            src: IterSrc::MapValues { map: (**recv).clone(), k_ty: k, v_ty: v.clone() },
                            stages: Vec::new(),
                            elem_ty: v,
                            is_pair2: None,
                        });
                    }
                }
                if name == "entries" && args.is_empty() {
                    if let Some((k, v)) = self.resolve_map_ty(recv) {
                        let pty = MTy::Pair(Box::new(k.clone()), Box::new(v.clone()));
                        self.synth_pairs.entry(MTy::pair_struct_name(&k, &v)).or_insert((k.clone(), v.clone()));
                        return Some(Pipeline::Single {
                            src: IterSrc::MapEntries { map: (**recv).clone(), k_ty: k, v_ty: v },
                            stages: Vec::new(),
                            elem_ty: pty,
                            is_pair2: None,
                        });
                    }
                }
                if (name == "iter" || name == "into_iter") && args.is_empty() {
                    return self.extract_pipeline(recv);
                }
                if name == "chain" && args.len() == 1 {
                    let left = self.extract_pipeline(recv)?;
                    let right = self.extract_pipeline(&args[0])?;
                    let elem_ty = left.elem_ty();
                    let is_pair2 = left.pair2();
                    return Some(Pipeline::Chain {
                        left: Box::new(left),
                        right: Box::new(right),
                        post_stages: Vec::new(),
                        elem_ty,
                        is_pair2,
                    });
                }
                if name == "zip" && args.len() == 1 {
                    let left = self.extract_pipeline(recv)?;
                    let right = self.extract_pipeline(&args[0])?;
                    let a_ty = left.elem_ty();
                    let b_ty = right.elem_ty();
                    let out_ty = MTy::Pair(Box::new(a_ty.clone()), Box::new(b_ty.clone()));
                    return Some(Pipeline::Zip {
                        left: Box::new(left),
                        right: Box::new(right),
                        stages: Vec::new(),
                        a_ty: a_ty.clone(),
                        b_ty: b_ty.clone(),
                        out_ty,
                        is_pair2: Some((a_ty, b_ty)),
                    });
                }
                if Self::is_stage_name(name, args.len()) {
                    let mut base = self.extract_pipeline(recv)?;
                    let (cur_el, cur_p2) = (base.elem_ty(), base.pair2());
                    let cb_params = match &cur_p2 {
                        Some((a, b)) => vec![a.clone(), b.clone()],
                        None => vec![cur_el.clone()],
                    };
                    let (stage, new_el, new_p2) = match name.as_str() {
                        "map" => {
                            let r = infer_cb_ret_in(self.cat, &self.vars, &args[0], &cb_params);
                            (IterStage::Map(args[0].clone(), r.clone()), r, None)
                        }
                        "filter" => (IterStage::Filter(args[0].clone()), cur_el, cur_p2),
                        "filter_map" => {
                            let opt = infer_cb_ret_in(self.cat, &self.vars, &args[0], &cb_params);
                            let inner = match opt {
                                MTy::Option(x) => *x,
                                _ => MTy::Unknown,
                            };
                            (IterStage::FilterMap(args[0].clone(), inner.clone()), inner, None)
                        }
                        "flat_map" => {
                            let ret = infer_cb_ret_in(self.cat, &self.vars, &args[0], &cb_params);
                            let (inner, _) = iter_ty_parts_in(self.cat, &ret);
                            (IterStage::FlatMap(args[0].clone(), inner.clone()), inner, None)
                        }
                        "flatten" => {
                            let (inner, _) = iter_ty_parts_in(self.cat, &cur_el);
                            (IterStage::Flatten(inner.clone()), inner, None)
                        }
                        "scan" => {
                            let st = self.infer_ty(&args[0]);
                            let opt = infer_cb_ret_in(self.cat, &self.vars, &args[1], &[st.clone(), cur_el.clone()]);
                            let inner = match opt {
                                MTy::Option(x) => *x,
                                _ => MTy::Unknown,
                            };
                            (IterStage::Scan(args[0].clone(), args[1].clone(), st, inner.clone()), inner, None)
                        }
                        "take" => (IterStage::Take(args[0].clone()), cur_el, cur_p2),
                        "take_while" => (IterStage::TakeWhile(args[0].clone()), cur_el, cur_p2),
                        "skip" => (IterStage::Skip(args[0].clone()), cur_el, cur_p2),
                        "skip_while" => (IterStage::SkipWhile(args[0].clone()), cur_el, cur_p2),
                        "step_by" => (IterStage::StepBy(args[0].clone()), cur_el, cur_p2),
                        "enumerate" => (IterStage::Enumerate, cur_el.clone(), Some((MTy::Int, cur_el))),
                        "chunks" => {
                            let is_bytes = matches!(base, Pipeline::Single { src: IterSrc::Bytes { .. }, .. }) || cur_el == MTy::Int && matches!(self.infer_ty(recv), MTy::Bytes);
                            let sl = if is_bytes { MTy::Bytes } else { MTy::Slice(Box::new(cur_el.clone())) };
                            (IterStage::Chunks(args[0].clone(), is_bytes, cur_el), sl, None)
                        }
                        "windows" => {
                            let is_bytes = matches!(base, Pipeline::Single { src: IterSrc::Bytes { .. }, .. }) || cur_el == MTy::Int && matches!(self.infer_ty(recv), MTy::Bytes);
                            let sl = if is_bytes { MTy::Bytes } else { MTy::Slice(Box::new(cur_el.clone())) };
                            (IterStage::Windows(args[0].clone(), is_bytes, cur_el), sl, None)
                        }
                        "inspect" => (IterStage::Inspect(args[0].clone()), cur_el, cur_p2),
                        _ => return None,
                    };
                    base.push_stage(stage, new_el, new_p2);
                    return Some(base);
                }
                self.extract_src_pipeline(e)
            }
            _ => self.extract_src_pipeline(e),
        }
    }

    fn is_stage_name(name: &str, nargs: usize) -> bool {
        match name {
            "flatten" | "enumerate" => nargs == 0,
            "map" | "filter" | "filter_map" | "flat_map" | "take" | "take_while"
            | "skip" | "skip_while" | "step_by" | "chunks" | "windows" | "inspect" => nargs == 1,
            "scan" => nargs == 2,
            _ => false,
        }
    }

    fn extract_src_pipeline(&mut self, e: &Expr) -> Option<Pipeline> {
        if let Some((k, v)) = self.resolve_map_ty(e) {
            let pty = MTy::Pair(Box::new(k.clone()), Box::new(v.clone()));
            self.synth_pairs.entry(MTy::pair_struct_name(&k, &v)).or_insert((k.clone(), v.clone()));
            return Some(Pipeline::Single {
                src: IterSrc::MapEntries { map: e.clone(), k_ty: k, v_ty: v },
                stages: Vec::new(),
                elem_ty: pty,
                is_pair2: None,
            });
        }
        let ty = self.infer_ty(e);
        match ty {
            MTy::Vec(el) => Some(Pipeline::Single {
                src: IterSrc::Vec { src: e.clone(), elem_ty: (*el).clone() },
                stages: Vec::new(),
                elem_ty: *el,
                is_pair2: None,
            }),
            MTy::Slice(el) => Some(Pipeline::Single {
                src: IterSrc::Slice { src: e.clone(), elem_ty: (*el).clone() },
                stages: Vec::new(),
                elem_ty: *el,
                is_pair2: None,
            }),
            MTy::Bytes => Some(Pipeline::Single {
                src: IterSrc::Bytes { src: e.clone() },
                stages: Vec::new(),
                elem_ty: MTy::Int,
                is_pair2: None,
            }),
            MTy::Option(el) => Some(Pipeline::Single {
                src: IterSrc::Option { src: e.clone(), elem_ty: (*el).clone() },
                stages: Vec::new(),
                elem_ty: *el,
                is_pair2: None,
            }),
            MTy::Result(_, ok) => Some(Pipeline::Single {
                src: IterSrc::Result { src: e.clone(), elem_ty: (*ok).clone() },
                stages: Vec::new(),
                elem_ty: *ok,
                is_pair2: None,
            }),
            MTy::Named(ref n) if self.cat.seq_impls.contains_key(n) => {
                let (lf, af, el) = self.cat.seq_impls[n].clone();
                Some(Pipeline::Single {
                    src: IterSrc::Seq { src: e.clone(), len_fn: lf, at_fn: af, elem_ty: el.clone() },
                    stages: Vec::new(),
                    elem_ty: el,
                    is_pair2: None,
                })
            }
            _ => None,
        }
    }
}

impl Pipeline {
    fn elem_ty(&self) -> MTy {
        match self {
            Pipeline::Single { elem_ty, .. } | Pipeline::Chain { elem_ty, .. } => elem_ty.clone(),
            Pipeline::Zip { out_ty, .. } => out_ty.clone(),
        }
    }

    fn pair2(&self) -> Option<(MTy, MTy)> {
        match self {
            Pipeline::Single { is_pair2, .. }
            | Pipeline::Chain { is_pair2, .. }
            | Pipeline::Zip { is_pair2, .. } => is_pair2.clone(),
        }
    }

    fn push_stage(&mut self, st: IterStage, new_el: MTy, new_p2: Option<(MTy, MTy)>) {
        match self {
            Pipeline::Single { stages, elem_ty, is_pair2, .. }
            | Pipeline::Zip { stages, out_ty: elem_ty, is_pair2, .. } => {
                stages.push(st);
                *elem_ty = new_el;
                *is_pair2 = new_p2;
            }
            Pipeline::Chain { post_stages, elem_ty, is_pair2, .. } => {
                post_stages.push(st);
                *elem_ty = new_el;
                *is_pair2 = new_p2;
            }
        }
    }
}

struct StagePrep {
    pre_stmts: Vec<Stmt>,
    state: Vec<StageState>,
}

enum StageState {
    Map(Expr, MTy),
    Filter(Expr),
    FilterMap(Expr, MTy),
    FlatMap(Expr),
    Flatten,
    Scan { cb: Expr, state_var: String, out_ty: MTy },
    Take { rem_var: String, has_limit_expr: bool },
    TakeWhile(Expr),
    Skip { rem_var: String },
    SkipWhile { flag_var: String, pred: Expr },
    StepBy { rem_var: String, step_var: String },
    Enumerate { idx_var: String },
    Chunks { size: Expr, is_bytes: bool, elem_ty: MTy },
    Windows { size: Expr, is_bytes: bool, elem_ty: MTy },
    Inspect(Expr),
}

impl<'a> FuseCtx<'a> {
    fn prep_src(&mut self, src: IterSrc, line: usize, pre_stmts: &mut Vec<Stmt>) -> IterSrc {
        let mut bind_if_non_var = |e: Expr, pfx: &str| -> Expr {
            if matches!(&e.kind, ExprKind::Var(_)) {
                e
            } else {
                let v = self.fresh(pfx);
                pre_stmts.push(Stmt::Let { name: v.clone(), ty: None, value: e, line });
                Self::vexpr(line, &v)
            }
        };
        match src {
            IterSrc::Range { lo, hi } => {
                let lov = bind_if_non_var(lo, "lo");
                let hiv = bind_if_non_var(hi, "hi");
                IterSrc::Range { lo: lov, hi: hiv }
            }
            IterSrc::Vec { src, elem_ty } => IterSrc::Vec { src: bind_if_non_var(src, "src"), elem_ty },
            IterSrc::Slice { src, elem_ty } => IterSrc::Slice { src: bind_if_non_var(src, "src"), elem_ty },
            IterSrc::Bytes { src } => IterSrc::Bytes { src: bind_if_non_var(src, "src") },
            IterSrc::SubSlice { src, lo, len, is_bytes, elem_ty } => IterSrc::SubSlice {
                src: bind_if_non_var(src, "src"),
                lo: bind_if_non_var(lo, "off"),
                len: bind_if_non_var(len, "len"),
                is_bytes,
                elem_ty,
            },
            IterSrc::Option { src, elem_ty } => IterSrc::Option { src: bind_if_non_var(src, "opt"), elem_ty },
            IterSrc::Result { src, elem_ty } => IterSrc::Result { src: bind_if_non_var(src, "res"), elem_ty },
            IterSrc::Seq { src, len_fn, at_fn, elem_ty } => IterSrc::Seq {
                src: bind_if_non_var(src, "seq"),
                len_fn,
                at_fn,
                elem_ty,
            },
            IterSrc::MapKeys { map, k_ty, v_ty } => IterSrc::MapKeys { map: bind_if_non_var(map, "m"), k_ty, v_ty },
            IterSrc::MapValues { map, k_ty, v_ty } => IterSrc::MapValues { map: bind_if_non_var(map, "m"), k_ty, v_ty },
            IterSrc::MapEntries { map, k_ty, v_ty } => IterSrc::MapEntries { map: bind_if_non_var(map, "m"), k_ty, v_ty },
        }
    }

    fn compute_src_bounds(
        &mut self,
        src: &IterSrc,
        line: usize,
        pre_stmts: &mut Vec<Stmt>,
    ) -> (Expr, Expr, SizeHint) {
        let max0 = |lo: Expr, hi: Expr| {
            let cond = Self::bin(line, BinOp::Gt, hi.clone(), lo.clone());
            let diff = Self::bin(line, BinOp::Sub, hi, lo);
            Self::ex(
                line,
                ExprKind::If {
                    cond: Box::new(cond),
                    then: Block { stmts: vec![], tail: Some(Box::new(diff)) },
                    els: Some(Block { stmts: vec![], tail: Some(Box::new(Self::iexpr(line, 0))) }),
                },
            )
        };
        match src {
            IterSrc::Range { lo, hi } => {
                let n = self.fresh("rn");
                pre_stmts.push(Stmt::Let { name: n.clone(), ty: None, value: max0(lo.clone(), hi.clone()), line });
                (lo.clone(), hi.clone(), SizeHint::Exact(Self::vexpr(line, &n)))
            }
            IterSrc::Vec { src, .. } | IterSrc::Slice { src, .. } => {
                let n = self.fresh("n");
                pre_stmts.push(Stmt::Let {
                    name: n.clone(),
                    ty: None,
                    value: Self::call_expr(line, "vec_len", vec![src.clone()]),
                    line,
                });
                (Self::iexpr(line, 0), Self::vexpr(line, &n), SizeHint::Exact(Self::vexpr(line, &n)))
            }
            IterSrc::Bytes { src } => {
                let n = self.fresh("n");
                pre_stmts.push(Stmt::Let {
                    name: n.clone(),
                    ty: None,
                    value: Self::call_expr(line, "bytes_len", vec![src.clone()]),
                    line,
                });
                (Self::iexpr(line, 0), Self::vexpr(line, &n), SizeHint::Exact(Self::vexpr(line, &n)))
            }
            IterSrc::SubSlice { lo, len, .. } => {
                let end = Self::bin(line, BinOp::Add, lo.clone(), len.clone());
                let n = self.fresh("n");
                pre_stmts.push(Stmt::Let { name: n.clone(), ty: None, value: end, line });
                (lo.clone(), Self::vexpr(line, &n), SizeHint::Exact(len.clone()))
            }
            IterSrc::Seq { src, len_fn, .. } => {
                let n = self.fresh("n");
                pre_stmts.push(Stmt::Let {
                    name: n.clone(),
                    ty: None,
                    value: Self::call_expr(line, len_fn, vec![src.clone()]),
                    line,
                });
                (Self::iexpr(line, 0), Self::vexpr(line, &n), SizeHint::Exact(Self::vexpr(line, &n)))
            }
            IterSrc::MapKeys { map, k_ty, v_ty }
            | IterSrc::MapValues { map, k_ty, v_ty }
            | IterSrc::MapEntries { map, k_ty, v_ty } => {
                let len_expr = if Self::map_uses_inline_st(k_ty, v_ty) {
                    self.need_st_mi |= *k_ty == MTy::Int;
                    self.need_st_hk |= *k_ty == MTy::Str;
                    Self::call_expr(line, "__st_len", vec![Self::ex(line, ExprKind::Field { base: Box::new(map.clone()), name: "tbl".to_string() })])
                } else {
                    Self::call_expr(line, "vec_len", vec![Self::ex(line, ExprKind::Field { base: Box::new(map.clone()), name: "keys".to_string() })])
                };
                let n = self.fresh("mn");
                pre_stmts.push(Stmt::Let { name: n.clone(), ty: None, value: len_expr, line });
                (Self::iexpr(line, 0), Self::vexpr(line, &n), SizeHint::Exact(Self::vexpr(line, &n)))
            }
            IterSrc::Option { .. } | IterSrc::Result { .. } => {
                (Self::iexpr(line, 0), Self::iexpr(line, 1), SizeHint::AtMost(Self::iexpr(line, 1)))
            }
        }
    }

    fn map_uses_inline_st(k_ty: &MTy, v_ty: &MTy) -> bool {
        *v_ty == MTy::Int && (*k_ty == MTy::Int || *k_ty == MTy::Str)
    }

    fn oob_trap_if(&mut self, cond: Expr, line: usize, out: &mut Vec<Stmt>) {
        let dummy = self.fresh("oob");
        let trap_b = Block {
            stmts: vec![
                Stmt::Let { name: dummy.clone(), ty: None, value: Self::ex(line, ExprKind::VecLit(vec![Self::iexpr(line, 0)])), line },
                Stmt::Discard(Self::ex(line, ExprKind::Index { base: Box::new(Self::vexpr(line, &dummy)), index: Box::new(Self::iexpr(line, 1)) })),
            ],
            tail: None,
        };
        out.push(Stmt::Expr(Self::ex(line, ExprKind::If { cond: Box::new(cond), then: trap_b, els: None })));
    }

    fn prepare_stages(
        &mut self,
        stages: &[IterStage],
        line: usize,
    ) -> StagePrep {
        let mut pre_stmts = Vec::new();
        let mut state = Vec::with_capacity(stages.len());
        for st in stages {
            match st {
                IterStage::Map(cb, out_ty) => state.push(StageState::Map(cb.clone(), out_ty.clone())),
                IterStage::Filter(cb) => state.push(StageState::Filter(cb.clone())),
                IterStage::FilterMap(cb, out_ty) => state.push(StageState::FilterMap(cb.clone(), out_ty.clone())),
                IterStage::FlatMap(cb, _) => state.push(StageState::FlatMap(cb.clone())),
                IterStage::Flatten(_) => state.push(StageState::Flatten),
                IterStage::Scan(init, cb, _, out_ty) => {
                    let sv = self.fresh("sc");
                    pre_stmts.push(Stmt::Var { name: sv.clone(), ty: None, value: init.clone(), line });
                    state.push(StageState::Scan { cb: cb.clone(), state_var: sv, out_ty: out_ty.clone() });
                }
                IterStage::Take(n) => {
                    let rv = self.fresh("tk");
                    pre_stmts.push(Stmt::Var { name: rv.clone(), ty: None, value: n.clone(), line });
                    state.push(StageState::Take { rem_var: rv, has_limit_expr: true });
                }
                IterStage::TakeWhile(cb) => state.push(StageState::TakeWhile(cb.clone())),
                IterStage::Skip(n) => {
                    let rv = self.fresh("sk");
                    pre_stmts.push(Stmt::Var { name: rv.clone(), ty: None, value: n.clone(), line });
                    state.push(StageState::Skip { rem_var: rv });
                }
                IterStage::SkipWhile(cb) => {
                    let fv = self.fresh("sw");
                    pre_stmts.push(Stmt::Var { name: fv.clone(), ty: None, value: Self::ex(line, ExprKind::Bool(true)), line });
                    state.push(StageState::SkipWhile { flag_var: fv, pred: cb.clone() });
                }
                IterStage::StepBy(step) => {
                    let sv = self.fresh("step");
                    pre_stmts.push(Stmt::Let { name: sv.clone(), ty: None, value: step.clone(), line });
                    self.oob_trap_if(Self::bin(line, BinOp::Le, Self::vexpr(line, &sv), Self::iexpr(line, 0)), line, &mut pre_stmts);
                    let rv = self.fresh("strem");
                    pre_stmts.push(Stmt::Var { name: rv.clone(), ty: None, value: Self::iexpr(line, 0), line });
                    state.push(StageState::StepBy { rem_var: rv, step_var: sv });
                }
                IterStage::Enumerate => {
                    let iv = self.fresh("ei");
                    pre_stmts.push(Stmt::Var { name: iv.clone(), ty: None, value: Self::iexpr(line, 0), line });
                    state.push(StageState::Enumerate { idx_var: iv });
                }
                IterStage::Chunks(sz, ib, el) => {
                    let sv = self.fresh("csz");
                    pre_stmts.push(Stmt::Let { name: sv.clone(), ty: None, value: sz.clone(), line });
                    self.oob_trap_if(Self::bin(line, BinOp::Le, Self::vexpr(line, &sv), Self::iexpr(line, 0)), line, &mut pre_stmts);
                    state.push(StageState::Chunks { size: Self::vexpr(line, &sv), is_bytes: *ib, elem_ty: el.clone() });
                }
                IterStage::Windows(sz, ib, el) => {
                    let sv = self.fresh("wsz");
                    pre_stmts.push(Stmt::Let { name: sv.clone(), ty: None, value: sz.clone(), line });
                    self.oob_trap_if(Self::bin(line, BinOp::Le, Self::vexpr(line, &sv), Self::iexpr(line, 0)), line, &mut pre_stmts);
                    state.push(StageState::Windows { size: Self::vexpr(line, &sv), is_bytes: *ib, elem_ty: el.clone() });
                }
                IterStage::Inspect(cb) => state.push(StageState::Inspect(cb.clone())),
            }
        }
        StagePrep { pre_stmts, state }
    }

    fn estimate_hint(
        &mut self,
        p: &Pipeline,
        line: usize,
        pre_stmts: &mut Vec<Stmt>,
    ) -> (Pipeline, SizeHint) {
        let min_e = |a: Expr, b: Expr| {
            let cond = Self::bin(line, BinOp::Lt, a.clone(), b.clone());
            Self::ex(
                line,
                ExprKind::If {
                    cond: Box::new(cond),
                    then: Block { stmts: vec![], tail: Some(Box::new(a)) },
                    els: Some(Block { stmts: vec![], tail: Some(Box::new(b)) }),
                },
            )
        };
        let clamp0 = |x: Expr| {
            let cond = Self::bin(line, BinOp::Gt, x.clone(), Self::iexpr(line, 0));
            Self::ex(
                line,
                ExprKind::If {
                    cond: Box::new(cond),
                    then: Block { stmts: vec![], tail: Some(Box::new(x)) },
                    els: Some(Block { stmts: vec![], tail: Some(Box::new(Self::iexpr(line, 0))) }),
                },
            )
        };
        match p.clone() {
            Pipeline::Single { src, mut stages, elem_ty, is_pair2 } => {
                let src = self.prep_src(src, line, pre_stmts);
                let (_, _, mut hint) = self.compute_src_bounds(&src, line, pre_stmts);
                // Optimize leading Skip / Take / StepBy / Chunks / Windows hints cleanly
                for st in &mut stages {
                    match st {
                        IterStage::Map(..) | IterStage::Inspect(..) | IterStage::Enumerate => {}
                        IterStage::Filter(..) | IterStage::FilterMap(..) | IterStage::TakeWhile(..) | IterStage::SkipWhile(..) | IterStage::Scan(..) => {
                            hint = hint.clamp_at_most();
                        }
                        IterStage::FlatMap(..) | IterStage::Flatten(..) => {
                            hint = SizeHint::Unknown;
                        }
                        IterStage::Take(n_expr) => {
                            let nv = self.fresh("tkn");
                            pre_stmts.push(Stmt::Let { name: nv.clone(), ty: None, value: clamp0(n_expr.clone()), line });
                            *n_expr = Self::vexpr(line, &nv);
                            hint = match hint {
                                SizeHint::Exact(cur) => SizeHint::Exact(min_e(cur, Self::vexpr(line, &nv))),
                                SizeHint::AtMost(cur) => SizeHint::AtMost(min_e(cur, Self::vexpr(line, &nv))),
                                SizeHint::Unknown => SizeHint::AtMost(Self::vexpr(line, &nv)),
                            };
                        }
                        IterStage::Skip(n_expr) => {
                            let nv = self.fresh("skn");
                            pre_stmts.push(Stmt::Let { name: nv.clone(), ty: None, value: clamp0(n_expr.clone()), line });
                            *n_expr = Self::vexpr(line, &nv);
                            hint = match hint {
                                SizeHint::Exact(cur) => SizeHint::Exact(clamp0(Self::bin(line, BinOp::Sub, cur, Self::vexpr(line, &nv)))),
                                SizeHint::AtMost(cur) => SizeHint::AtMost(clamp0(Self::bin(line, BinOp::Sub, cur, Self::vexpr(line, &nv)))),
                                SizeHint::Unknown => SizeHint::Unknown,
                            };
                        }
                        IterStage::StepBy(s_expr) => {
                            let sv = self.fresh("stn");
                            pre_stmts.push(Stmt::Let { name: sv.clone(), ty: None, value: s_expr.clone(), line });
                            *s_expr = Self::vexpr(line, &sv);
                            hint = match hint {
                                SizeHint::Exact(cur) => {
                                    // (cur + sv - 1) / sv when cur > 0 else 0
                                    let num = Self::bin(line, BinOp::Add, cur.clone(), Self::bin(line, BinOp::Sub, Self::vexpr(line, &sv), Self::iexpr(line, 1)));
                                    let div = Self::bin(line, BinOp::Div, num, Self::vexpr(line, &sv));
                                    let e = Self::ex(
                                        line,
                                        ExprKind::If {
                                            cond: Box::new(Self::bin(line, BinOp::Gt, cur, Self::iexpr(line, 0))),
                                            then: Block { stmts: vec![], tail: Some(Box::new(div)) },
                                            els: Some(Block { stmts: vec![], tail: Some(Box::new(Self::iexpr(line, 0))) }),
                                        },
                                    );
                                    SizeHint::Exact(e)
                                }
                                SizeHint::AtMost(cur) => SizeHint::AtMost(cur),
                                SizeHint::Unknown => SizeHint::Unknown,
                            };
                        }
                        IterStage::Chunks(sz_expr, _, _) => {
                            let sv = self.fresh("chn");
                            pre_stmts.push(Stmt::Let { name: sv.clone(), ty: None, value: sz_expr.clone(), line });
                            *sz_expr = Self::vexpr(line, &sv);
                            hint = match hint {
                                SizeHint::Exact(cur) => {
                                    let num = Self::bin(line, BinOp::Add, cur.clone(), Self::bin(line, BinOp::Sub, Self::vexpr(line, &sv), Self::iexpr(line, 1)));
                                    let div = Self::bin(line, BinOp::Div, num, Self::vexpr(line, &sv));
                                    let e = Self::ex(
                                        line,
                                        ExprKind::If {
                                            cond: Box::new(Self::bin(line, BinOp::Gt, cur, Self::iexpr(line, 0))),
                                            then: Block { stmts: vec![], tail: Some(Box::new(div)) },
                                            els: Some(Block { stmts: vec![], tail: Some(Box::new(Self::iexpr(line, 0))) }),
                                        },
                                    );
                                    SizeHint::Exact(e)
                                }
                                _ => SizeHint::Unknown,
                            };
                        }
                        IterStage::Windows(sz_expr, _, _) => {
                            let sv = self.fresh("win");
                            pre_stmts.push(Stmt::Let { name: sv.clone(), ty: None, value: sz_expr.clone(), line });
                            *sz_expr = Self::vexpr(line, &sv);
                            hint = match hint {
                                SizeHint::Exact(cur) => {
                                    let e = clamp0(Self::bin(line, BinOp::Add, Self::bin(line, BinOp::Sub, cur, Self::vexpr(line, &sv)), Self::iexpr(line, 1)));
                                    SizeHint::Exact(e)
                                }
                                _ => SizeHint::Unknown,
                            };
                        }
                    }
                }
                (Pipeline::Single { src, stages, elem_ty, is_pair2 }, hint)
            }
            Pipeline::Chain { left, right, mut post_stages, elem_ty, is_pair2 } => {
                let (l2, lh) = self.estimate_hint(&left, line, pre_stmts);
                let (r2, rh) = self.estimate_hint(&right, line, pre_stmts);
                let mut hint = match (lh, rh) {
                    (SizeHint::Exact(a), SizeHint::Exact(b)) => SizeHint::Exact(Self::bin(line, BinOp::Add, a, b)),
                    (SizeHint::Exact(a) | SizeHint::AtMost(a), SizeHint::Exact(b) | SizeHint::AtMost(b)) => {
                        SizeHint::AtMost(Self::bin(line, BinOp::Add, a, b))
                    }
                    _ => SizeHint::Unknown,
                };
                for st in &mut post_stages {
                    match st {
                        IterStage::Map(..) | IterStage::Inspect(..) | IterStage::Enumerate => {}
                        IterStage::Filter(..) | IterStage::FilterMap(..) | IterStage::TakeWhile(..) | IterStage::SkipWhile(..) | IterStage::Scan(..) => {
                            hint = hint.clamp_at_most();
                        }
                        IterStage::FlatMap(..) | IterStage::Flatten(..) => hint = SizeHint::Unknown,
                        IterStage::Take(n_expr) => {
                            let nv = self.fresh("tkn");
                            pre_stmts.push(Stmt::Let { name: nv.clone(), ty: None, value: clamp0(n_expr.clone()), line });
                            *n_expr = Self::vexpr(line, &nv);
                            hint = match hint {
                                SizeHint::Exact(cur) => SizeHint::Exact(min_e(cur, Self::vexpr(line, &nv))),
                                SizeHint::AtMost(cur) => SizeHint::AtMost(min_e(cur, Self::vexpr(line, &nv))),
                                SizeHint::Unknown => SizeHint::AtMost(Self::vexpr(line, &nv)),
                            };
                        }
                        IterStage::Skip(n_expr) => {
                            let nv = self.fresh("skn");
                            pre_stmts.push(Stmt::Let { name: nv.clone(), ty: None, value: clamp0(n_expr.clone()), line });
                            *n_expr = Self::vexpr(line, &nv);
                            hint = match hint {
                                SizeHint::Exact(cur) => SizeHint::Exact(clamp0(Self::bin(line, BinOp::Sub, cur, Self::vexpr(line, &nv)))),
                                SizeHint::AtMost(cur) => SizeHint::AtMost(clamp0(Self::bin(line, BinOp::Sub, cur, Self::vexpr(line, &nv)))),
                                SizeHint::Unknown => SizeHint::Unknown,
                            };
                        }
                        _ => hint = hint.clamp_at_most(),
                    }
                }
                (Pipeline::Chain { left: Box::new(l2), right: Box::new(r2), post_stages, elem_ty, is_pair2 }, hint)
            }
            Pipeline::Zip { left, right, mut stages, a_ty, b_ty, out_ty, is_pair2 } => {
                let (l2, lh) = self.estimate_hint(&left, line, pre_stmts);
                let (r2, rh) = self.estimate_hint(&right, line, pre_stmts);
                let mut hint = match (lh, rh) {
                    (SizeHint::Exact(a), SizeHint::Exact(b)) => SizeHint::Exact(min_e(a, b)),
                    (SizeHint::Exact(a) | SizeHint::AtMost(a), SizeHint::Exact(b) | SizeHint::AtMost(b)) => {
                        SizeHint::AtMost(min_e(a, b))
                    }
                    (SizeHint::Exact(a) | SizeHint::AtMost(a), SizeHint::Unknown)
                    | (SizeHint::Unknown, SizeHint::Exact(a) | SizeHint::AtMost(a)) => SizeHint::AtMost(a),
                    _ => SizeHint::Unknown,
                };
                for st in &mut stages {
                    match st {
                        IterStage::Map(..) | IterStage::Inspect(..) | IterStage::Enumerate => {}
                        IterStage::Take(n_expr) => {
                            let nv = self.fresh("tkn");
                            pre_stmts.push(Stmt::Let { name: nv.clone(), ty: None, value: clamp0(n_expr.clone()), line });
                            *n_expr = Self::vexpr(line, &nv);
                            hint = match hint {
                                SizeHint::Exact(cur) => SizeHint::Exact(min_e(cur, Self::vexpr(line, &nv))),
                                SizeHint::AtMost(cur) => SizeHint::AtMost(min_e(cur, Self::vexpr(line, &nv))),
                                SizeHint::Unknown => SizeHint::AtMost(Self::vexpr(line, &nv)),
                            };
                        }
                        _ => hint = hint.clamp_at_most(),
                    }
                }
                (Pipeline::Zip { left: Box::new(l2), right: Box::new(r2), stages, a_ty, b_ty, out_ty, is_pair2 }, hint)
            }
        }
    }

    fn emit_src_elem(&mut self, src: &IterSrc, idx: Expr, line: usize) -> Expr {
        match src {
            IterSrc::Range { .. } => idx,
            IterSrc::Vec { src, .. } | IterSrc::Slice { src, .. } | IterSrc::SubSlice { src, is_bytes: false, .. } => {
                Self::ex(line, ExprKind::Index { base: Box::new(src.clone()), index: Box::new(idx) })
            }
            IterSrc::Bytes { src } | IterSrc::SubSlice { src, is_bytes: true, .. } => {
                Self::call_expr(line, "widen", vec![Self::call_expr(line, "bytes_get", vec![src.clone(), idx])])
            }
            IterSrc::Seq { src, at_fn, .. } => Self::call_expr(line, at_fn, vec![src.clone(), idx]),
            IterSrc::MapKeys { map, k_ty, v_ty } => {
                if Self::map_uses_inline_st(k_ty, v_ty) {
                    let tbl = Self::ex(line, ExprKind::Field { base: Box::new(map.clone()), name: "tbl".to_string() });
                    if *k_ty == MTy::Int {
                        self.need_st_mi = true;
                        Self::call_expr(line, "__st_mi_key_at", vec![tbl, idx])
                    } else {
                        self.need_st_hk = true;
                        Self::call_expr(line, "__st_hk_key_str", vec![tbl, idx])
                    }
                } else {
                    let keys = Self::ex(line, ExprKind::Field { base: Box::new(map.clone()), name: "keys".to_string() });
                    Self::ex(line, ExprKind::Index { base: Box::new(keys), index: Box::new(idx) })
                }
            }
            IterSrc::MapValues { map, k_ty, v_ty } => {
                if Self::map_uses_inline_st(k_ty, v_ty) {
                    let tbl = Self::ex(line, ExprKind::Field { base: Box::new(map.clone()), name: "tbl".to_string() });
                    if *k_ty == MTy::Int {
                        self.need_st_mi = true;
                        Self::call_expr(line, "__st_mi_val_at", vec![tbl, idx])
                    } else {
                        self.need_st_hk = true;
                        Self::call_expr(line, "__st_hk_val_at", vec![tbl, idx])
                    }
                } else {
                    let vals = Self::ex(line, ExprKind::Field { base: Box::new(map.clone()), name: "vals".to_string() });
                    Self::ex(line, ExprKind::Index { base: Box::new(vals), index: Box::new(idx) })
                }
            }
            IterSrc::MapEntries { map, k_ty, v_ty } => {
                let sname = MTy::pair_struct_name(k_ty, v_ty);
                self.synth_pairs.entry(sname.clone()).or_insert((k_ty.clone(), v_ty.clone()));
                let (kf, vf) = if Self::map_uses_inline_st(k_ty, v_ty) {
                    let tbl = Self::ex(line, ExprKind::Field { base: Box::new(map.clone()), name: "tbl".to_string() });
                    if *k_ty == MTy::Int {
                        self.need_st_mi = true;
                        (
                            Self::call_expr(line, "__st_mi_key_at", vec![tbl.clone(), idx.clone()]),
                            Self::call_expr(line, "__st_mi_val_at", vec![tbl, idx]),
                        )
                    } else {
                        self.need_st_hk = true;
                        (
                            Self::call_expr(line, "__st_hk_key_str", vec![tbl.clone(), idx.clone()]),
                            Self::call_expr(line, "__st_hk_val_at", vec![tbl, idx]),
                        )
                    }
                } else {
                    let keys = Self::ex(line, ExprKind::Field { base: Box::new(map.clone()), name: "keys".to_string() });
                    let vals = Self::ex(line, ExprKind::Field { base: Box::new(map.clone()), name: "vals".to_string() });
                    (
                        Self::ex(line, ExprKind::Index { base: Box::new(keys), index: Box::new(idx.clone()) }),
                        Self::ex(line, ExprKind::Index { base: Box::new(vals), index: Box::new(idx) }),
                    )
                };
                Self::ex(
                    line,
                    ExprKind::StructLit {
                        name: sname,
                        fields: vec![("first".to_string(), kf), ("second".to_string(), vf)],
                    },
                )
            }
            IterSrc::Option { .. } | IterSrc::Result { .. } => idx,
        }
    }

    fn emit_stages_chain(
        &mut self,
        stages: &mut [StageState],
        vals: Vec<Expr>,
        slice_view: Option<SliceView>,
        done_var: Option<&str>,
        line: usize,
        out_stmts: &mut Vec<Stmt>,
        sink: &mut dyn FnMut(&mut FuseCtx<'a>, Vec<Expr>, Option<SliceView>, &mut Vec<Stmt>),
    ) {
        if stages.is_empty() {
            sink(self, vals, slice_view, out_stmts);
            return;
        }
        let (first, rest) = stages.split_first_mut().unwrap();
        let svs = [slice_view.clone(), None];
        match first {
            StageState::Map(cb, out_ty) => {
                let res = self.inline_callable(cb, &vals, &svs, &[None, None], false, line);
                let res_ty = if *out_ty != MTy::Unknown { out_ty.clone() } else { self.infer_ty(&res) };
                let y = self.fresh("m");
                let vmark = self.vars.len();
                self.vars.push((y.clone(), res_ty));
                out_stmts.push(Stmt::Let { name: y.clone(), ty: None, value: res, line });
                self.emit_stages_chain(rest, vec![Self::vexpr(line, &y)], None, done_var, line, out_stmts, sink);
                self.vars.truncate(vmark);
            }
            StageState::Filter(cb) => {
                let cond = self.inline_callable(cb, &vals, &svs, &[None, None], false, line);
                let mut then_stmts = Vec::new();
                self.emit_stages_chain(rest, vals, slice_view, done_var, line, &mut then_stmts, sink);
                out_stmts.push(Stmt::Expr(Self::ex(
                    line,
                    ExprKind::If {
                        cond: Box::new(cond),
                        then: Block { stmts: then_stmts, tail: None },
                        els: None,
                    },
                )));
            }
            StageState::FilterMap(cb, out_ty) => {
                let opt = self.inline_callable(cb, &vals, &svs, &[None, None], false, line);
                let y = self.fresh("fm");
                let res_ty = if *out_ty != MTy::Unknown {
                    out_ty.clone()
                } else if let MTy::Option(inner) = self.infer_ty(&opt) {
                    *inner
                } else {
                    MTy::Unknown
                };
                let vmark = self.vars.len();
                self.vars.push((y.clone(), res_ty));
                let mut some_stmts = Vec::new();
                self.emit_stages_chain(rest, vec![Self::vexpr(line, &y)], None, done_var, line, &mut some_stmts, sink);
                self.vars.truncate(vmark);
                out_stmts.push(Stmt::Expr(Self::ex(
                    line,
                    ExprKind::Match {
                        scrut: Box::new(opt),
                        arms: vec![
                            Arm {
                                pat: Pat::Variant { ty: String::new(), name: "Some".to_string(), binds: vec![y] },
                                body: Self::ex(line, ExprKind::Block(Block { stmts: some_stmts, tail: None })),
                                line,
                            },
                            Arm {
                                pat: Pat::Variant { ty: String::new(), name: "None".to_string(), binds: vec![] },
                                body: Self::ex(line, ExprKind::Block(Block { stmts: vec![], tail: None })),
                                line,
                            },
                        ],
                    },
                )));
            }
            StageState::Inspect(cb) => {
                let call = self.inline_callable(cb, &vals, &svs, &[None, None], false, line);
                out_stmts.push(Stmt::Discard(call));
                self.emit_stages_chain(rest, vals, slice_view, done_var, line, out_stmts, sink);
            }
            StageState::Take { rem_var, .. } => {
                let mut brk = Vec::new();
                if let Some(dv) = done_var {
                    brk.push(Stmt::SetVar { name: dv.to_string(), value: Self::ex(line, ExprKind::Bool(true)), line });
                }
                brk.push(Stmt::Break(line));
                out_stmts.push(Stmt::Expr(Self::ex(
                    line,
                    ExprKind::If {
                        cond: Box::new(Self::bin(line, BinOp::Le, Self::vexpr(line, rem_var), Self::iexpr(line, 0))),
                        then: Block { stmts: brk, tail: None },
                        els: None,
                    },
                )));
                out_stmts.push(Stmt::SetVar {
                    name: rem_var.clone(),
                    value: Self::bin(line, BinOp::Sub, Self::vexpr(line, rem_var), Self::iexpr(line, 1)),
                    line,
                });
                self.emit_stages_chain(rest, vals, slice_view, done_var, line, out_stmts, sink);
            }
            StageState::TakeWhile(cb) => {
                let cond = self.inline_callable(cb, &vals, &svs, &[None, None], false, line);
                let mut brk = Vec::new();
                if let Some(dv) = done_var {
                    brk.push(Stmt::SetVar { name: dv.to_string(), value: Self::ex(line, ExprKind::Bool(true)), line });
                }
                brk.push(Stmt::Break(line));
                out_stmts.push(Stmt::Expr(Self::ex(
                    line,
                    ExprKind::If {
                        cond: Box::new(Self::ex(line, ExprKind::Not(Box::new(cond)))),
                        then: Block { stmts: brk, tail: None },
                        els: None,
                    },
                )));
                self.emit_stages_chain(rest, vals, slice_view, done_var, line, out_stmts, sink);
            }
            StageState::Skip { rem_var } => {
                let mut sk = vec![
                    Stmt::SetVar {
                        name: rem_var.clone(),
                        value: Self::bin(line, BinOp::Sub, Self::vexpr(line, rem_var), Self::iexpr(line, 1)),
                        line,
                    },
                    Stmt::Continue(line),
                ];
                let _ = &mut sk;
                out_stmts.push(Stmt::Expr(Self::ex(
                    line,
                    ExprKind::If {
                        cond: Box::new(Self::bin(line, BinOp::Gt, Self::vexpr(line, rem_var), Self::iexpr(line, 0))),
                        then: Block { stmts: sk, tail: None },
                        els: None,
                    },
                )));
                self.emit_stages_chain(rest, vals, slice_view, done_var, line, out_stmts, sink);
            }
            StageState::SkipWhile { flag_var, pred } => {
                let pcond = self.inline_callable(pred, &vals, &svs, &[None, None], false, line);
                let inner_if = Self::ex(
                    line,
                    ExprKind::If {
                        cond: Box::new(pcond),
                        then: Block { stmts: vec![Stmt::Continue(line)], tail: None },
                        els: Some(Block {
                            stmts: vec![Stmt::SetVar {
                                name: flag_var.clone(),
                                value: Self::ex(line, ExprKind::Bool(false)),
                                line,
                            }],
                            tail: None,
                        }),
                    },
                );
                out_stmts.push(Stmt::Expr(Self::ex(
                    line,
                    ExprKind::If {
                        cond: Box::new(Self::vexpr(line, flag_var)),
                        then: Block { stmts: vec![Stmt::Expr(inner_if)], tail: None },
                        els: None,
                    },
                )));
                self.emit_stages_chain(rest, vals, slice_view, done_var, line, out_stmts, sink);
            }
            StageState::StepBy { rem_var, step_var } => {
                let dec = Block {
                    stmts: vec![
                        Stmt::SetVar {
                            name: rem_var.clone(),
                            value: Self::bin(line, BinOp::Sub, Self::vexpr(line, rem_var), Self::iexpr(line, 1)),
                            line,
                        },
                        Stmt::Continue(line),
                    ],
                    tail: None,
                };
                out_stmts.push(Stmt::Expr(Self::ex(
                    line,
                    ExprKind::If {
                        cond: Box::new(Self::bin(line, BinOp::Gt, Self::vexpr(line, rem_var), Self::iexpr(line, 0))),
                        then: dec,
                        els: None,
                    },
                )));
                out_stmts.push(Stmt::SetVar {
                    name: rem_var.clone(),
                    value: Self::bin(line, BinOp::Sub, Self::vexpr(line, step_var), Self::iexpr(line, 1)),
                    line,
                });
                self.emit_stages_chain(rest, vals, slice_view, done_var, line, out_stmts, sink);
            }
            StageState::Enumerate { idx_var } => {
                let has_continue = rest.iter().any(|s| {
                    matches!(
                        s,
                        StageState::Skip { .. } | StageState::SkipWhile { .. } | StageState::StepBy { .. }
                    )
                });
                if has_continue {
                    let cur = self.fresh("cur");
                    out_stmts.push(Stmt::Let { name: cur.clone(), ty: None, value: Self::vexpr(line, idx_var), line });
                    out_stmts.push(Stmt::SetVar {
                        name: idx_var.clone(),
                        value: Self::bin(line, BinOp::Add, Self::vexpr(line, idx_var), Self::iexpr(line, 1)),
                        line,
                    });
                    self.emit_stages_chain(
                        rest,
                        vec![Self::vexpr(line, &cur), vals[0].clone()],
                        None,
                        done_var,
                        line,
                        out_stmts,
                        sink,
                    );
                } else {
                    self.emit_stages_chain(
                        rest,
                        vec![Self::vexpr(line, idx_var), vals[0].clone()],
                        None,
                        done_var,
                        line,
                        out_stmts,
                        sink,
                    );
                    out_stmts.push(Stmt::SetVar {
                        name: idx_var.clone(),
                        value: Self::bin(line, BinOp::Add, Self::vexpr(line, idx_var), Self::iexpr(line, 1)),
                        line,
                    });
                }
            }
            StageState::Scan { cb, state_var, out_ty } => {
                let mut call_args = vec![Self::vexpr(line, state_var)];
                call_args.extend(vals);
                let opt = self.inline_callable(cb, &call_args, &[None, slice_view], &[Some(state_var.clone()), None], false, line);
                let y = self.fresh("scy");
                let vmark = self.vars.len();
                self.vars.push((y.clone(), out_ty.clone()));
                let mut some_stmts = Vec::new();
                self.emit_stages_chain(rest, vec![Self::vexpr(line, &y)], None, done_var, line, &mut some_stmts, sink);
                self.vars.truncate(vmark);
                let mut none_stmts = Vec::new();
                if let Some(dv) = done_var {
                    none_stmts.push(Stmt::SetVar { name: dv.to_string(), value: Self::ex(line, ExprKind::Bool(true)), line });
                }
                none_stmts.push(Stmt::Break(line));
                out_stmts.push(Stmt::Expr(Self::ex(
                    line,
                    ExprKind::Match {
                        scrut: Box::new(opt),
                        arms: vec![
                            Arm {
                                pat: Pat::Variant { ty: String::new(), name: "Some".to_string(), binds: vec![y] },
                                body: Self::ex(line, ExprKind::Block(Block { stmts: some_stmts, tail: None })),
                                line,
                            },
                            Arm {
                                pat: Pat::Variant { ty: String::new(), name: "None".to_string(), binds: vec![] },
                                body: Self::ex(line, ExprKind::Block(Block { stmts: none_stmts, tail: None })),
                                line,
                            },
                        ],
                    },
                )));
            }
            StageState::FlatMap(cb) => {
                let mut inner_expr = self.inline_callable(cb, &vals, &svs, &[None, None], false, line);
                while let ExprKind::Block(mut b) = inner_expr.kind {
                    out_stmts.append(&mut b.stmts);
                    match b.tail {
                        Some(t) => inner_expr = *t,
                        None => return,
                    }
                }
                if let Some(inner_pipe) = self.extract_pipeline(&inner_expr) {
                    let inner_done = match done_var {
                        Some(dv) => dv.to_string(),
                        None => self.fresh("fmd"),
                    };
                    if done_var.is_none() {
                        out_stmts.push(Stmt::Var { name: inner_done.clone(), ty: None, value: Self::ex(line, ExprKind::Bool(false)), line });
                    }
                    let mut rest_owned = rest.iter().map(|s| Self::clone_stage_state(s)).collect::<Vec<_>>();
                    self.emit_pipeline(inner_pipe, Some(&inner_done), line, out_stmts, &mut |ctx, ivals, isv, istmts| {
                        ctx.emit_stages_chain(&mut rest_owned, ivals, isv, Some(&inner_done), line, istmts, sink);
                    });
                    if done_var.is_some() {
                        out_stmts.push(Stmt::Expr(Self::ex(
                            line,
                            ExprKind::If {
                                cond: Box::new(Self::vexpr(line, &inner_done)),
                                then: Block { stmts: vec![Stmt::Break(line)], tail: None },
                                els: None,
                            },
                        )));
                    }
                }
            }
            StageState::Flatten => {
                let inner_expr = vals[0].clone();
                if let Some(inner_pipe) = self.extract_pipeline(&inner_expr) {
                    let inner_done = match done_var {
                        Some(dv) => dv.to_string(),
                        None => self.fresh("fld"),
                    };
                    if done_var.is_none() {
                        out_stmts.push(Stmt::Var { name: inner_done.clone(), ty: None, value: Self::ex(line, ExprKind::Bool(false)), line });
                    }
                    let mut rest_owned = rest.iter().map(|s| Self::clone_stage_state(s)).collect::<Vec<_>>();
                    self.emit_pipeline(inner_pipe, Some(&inner_done), line, out_stmts, &mut |ctx, ivals, isv, istmts| {
                        ctx.emit_stages_chain(&mut rest_owned, ivals, isv, Some(&inner_done), line, istmts, sink);
                    });
                    if done_var.is_some() {
                        out_stmts.push(Stmt::Expr(Self::ex(
                            line,
                            ExprKind::If {
                                cond: Box::new(Self::vexpr(line, &inner_done)),
                                then: Block { stmts: vec![Stmt::Break(line)], tail: None },
                                els: None,
                            },
                        )));
                    }
                }
            }
            StageState::Chunks { .. } | StageState::Windows { .. } => {
                // Handled at source level or when chained after non-contiguous stages.
                sink(self, vals, slice_view, out_stmts);
            }
        }
    }

    fn clone_stage_state(s: &StageState) -> StageState {
        match s {
            StageState::Map(e, t) => StageState::Map(e.clone(), t.clone()),
            StageState::Filter(e) => StageState::Filter(e.clone()),
            StageState::FilterMap(e, t) => StageState::FilterMap(e.clone(), t.clone()),
            StageState::FlatMap(e) => StageState::FlatMap(e.clone()),
            StageState::Flatten => StageState::Flatten,
            StageState::Scan { cb, state_var, out_ty } => StageState::Scan { cb: cb.clone(), state_var: state_var.clone(), out_ty: out_ty.clone() },
            StageState::Take { rem_var, has_limit_expr } => StageState::Take { rem_var: rem_var.clone(), has_limit_expr: *has_limit_expr },
            StageState::TakeWhile(e) => StageState::TakeWhile(e.clone()),
            StageState::Skip { rem_var } => StageState::Skip { rem_var: rem_var.clone() },
            StageState::SkipWhile { flag_var, pred } => StageState::SkipWhile { flag_var: flag_var.clone(), pred: pred.clone() },
            StageState::StepBy { rem_var, step_var } => StageState::StepBy { rem_var: rem_var.clone(), step_var: step_var.clone() },
            StageState::Enumerate { idx_var } => StageState::Enumerate { idx_var: idx_var.clone() },
            StageState::Chunks { size, is_bytes, elem_ty } => StageState::Chunks { size: size.clone(), is_bytes: *is_bytes, elem_ty: elem_ty.clone() },
            StageState::Windows { size, is_bytes, elem_ty } => StageState::Windows { size: size.clone(), is_bytes: *is_bytes, elem_ty: elem_ty.clone() },
            StageState::Inspect(e) => StageState::Inspect(e.clone()),
        }
    }

    fn is_contiguous_src(src: &IterSrc) -> bool {
        matches!(
            src,
            IterSrc::Vec { .. } | IterSrc::Slice { .. } | IterSrc::Bytes { .. } | IterSrc::SubSlice { .. }
        )
    }

    fn emit_pipeline(
        &mut self,
        p: Pipeline,
        done_var: Option<&str>,
        line: usize,
        out_stmts: &mut Vec<Stmt>,
        sink: &mut dyn FnMut(&mut FuseCtx<'a>, Vec<Expr>, Option<SliceView>, &mut Vec<Stmt>),
    ) {
        match p {
            Pipeline::Single { src, mut stages, elem_ty, .. } => {
                let src = self.prep_src(src, line, out_stmts);
                // Direct Chunks / Windows on contiguous source (`Vec`/`Slice`/`Bytes`/`SubSlice`) -> 0 copies, 0 allocs!
                if Self::is_contiguous_src(&src)
                    && matches!(stages.first(), Some(IterStage::Chunks(..) | IterStage::Windows(..)))
                {
                    let first = stages.remove(0);
                    let (start_e, end_e, _) = self.compute_src_bounds(&src, line, out_stmts);
                    let mut prep = self.prepare_stages(&stages, line);
                    out_stmts.append(&mut prep.pre_stmts);
                    let is_bytes = matches!(src, IterSrc::Bytes { .. } | IterSrc::SubSlice { is_bytes: true, .. });
                    let raw_src = match &src {
                        IterSrc::Vec { src, .. } | IterSrc::Slice { src, .. } | IterSrc::Bytes { src } | IterSrc::SubSlice { src, .. } => src.clone(),
                        _ => unreachable!(),
                    };
                    let off_var = self.fresh("off");
                    out_stmts.push(Stmt::Var { name: off_var.clone(), ty: None, value: start_e, line });
                    match first {
                        IterStage::Chunks(sz_e, _, el) => {
                            let sv = self.fresh("csz");
                            out_stmts.push(Stmt::Let { name: sv.clone(), ty: None, value: sz_e, line });
                            self.oob_trap_if(Self::bin(line, BinOp::Le, Self::vexpr(line, &sv), Self::iexpr(line, 0)), line, out_stmts);
                            let cond = Self::bin(line, BinOp::Lt, Self::vexpr(line, &off_var), end_e.clone());
                            let mut body = Vec::new();
                            let rem = Self::bin(line, BinOp::Sub, end_e, Self::vexpr(line, &off_var));
                            let clen_e = Self::ex(
                                line,
                                ExprKind::If {
                                    cond: Box::new(Self::bin(line, BinOp::Le, Self::vexpr(line, &sv), rem.clone())),
                                    then: Block { stmts: vec![], tail: Some(Box::new(Self::vexpr(line, &sv))) },
                                    els: Some(Block { stmts: vec![], tail: Some(Box::new(rem)) }),
                                },
                            );
                            let clen_var = self.fresh("clen");
                            let cur_off = self.fresh("coff");
                            body.push(Stmt::Let { name: clen_var.clone(), ty: None, value: clen_e, line });
                            body.push(Stmt::Let { name: cur_off.clone(), ty: None, value: Self::vexpr(line, &off_var), line });
                            body.push(Stmt::SetVar {
                                name: off_var.clone(),
                                value: Self::bin(line, BinOp::Add, Self::vexpr(line, &off_var), Self::vexpr(line, &sv)),
                                line,
                            });
                            let slice_v = SliceView {
                                src: raw_src.clone(),
                                off_var: cur_off.clone(),
                                len_var: clen_var.clone(),
                                is_bytes,
                                elem_ty: el,
                            };
                            let fallback_e = Self::call_expr(line, "slice", vec![raw_src, Self::vexpr(line, &cur_off), Self::vexpr(line, &clen_var)]);
                            self.emit_stages_chain(&mut prep.state, vec![fallback_e], Some(slice_v), done_var, line, &mut body, sink);
                            out_stmts.push(Stmt::While { cond, body: Block { stmts: body, tail: None }, line });
                            return;
                        }
                        IterStage::Windows(sz_e, _, el) => {
                            let sv = self.fresh("wsz");
                            out_stmts.push(Stmt::Let { name: sv.clone(), ty: None, value: sz_e, line });
                            self.oob_trap_if(Self::bin(line, BinOp::Le, Self::vexpr(line, &sv), Self::iexpr(line, 0)), line, out_stmts);
                            let cond = Self::bin(
                                line,
                                BinOp::Le,
                                Self::bin(line, BinOp::Add, Self::vexpr(line, &off_var), Self::vexpr(line, &sv)),
                                end_e,
                            );
                            let mut body = Vec::new();
                            let cur_off = self.fresh("woff");
                            body.push(Stmt::Let { name: cur_off.clone(), ty: None, value: Self::vexpr(line, &off_var), line });
                            body.push(Stmt::SetVar {
                                name: off_var.clone(),
                                value: Self::bin(line, BinOp::Add, Self::vexpr(line, &off_var), Self::iexpr(line, 1)),
                                line,
                            });
                            let slice_v = SliceView {
                                src: raw_src.clone(),
                                off_var: cur_off.clone(),
                                len_var: sv.clone(),
                                is_bytes,
                                elem_ty: el,
                            };
                            let fallback_e = Self::call_expr(line, "slice", vec![raw_src, Self::vexpr(line, &cur_off), Self::vexpr(line, &sv)]);
                            self.emit_stages_chain(&mut prep.state, vec![fallback_e], Some(slice_v), done_var, line, &mut body, sink);
                            out_stmts.push(Stmt::While { cond, body: Block { stmts: body, tail: None }, line });
                            return;
                        }
                        _ => unreachable!(),
                    }
                }

                // If Chunks/Windows appears AFTER non-contiguous stages, materialize into temp Vec first
                if let Some(cw_pos) = stages.iter().position(|s| matches!(s, IterStage::Chunks(..) | IterStage::Windows(..))) {
                    let pre_stages = stages[..cw_pos].to_vec();
                    let post_stages = stages[cw_pos..].to_vec();
                    let buf_el = match &post_stages[0] {
                        IterStage::Chunks(_, _, el) | IterStage::Windows(_, _, el) => el.clone(),
                        _ => elem_ty.clone(),
                    };
                    let tmp_v = self.fresh("cwbuf");
                    out_stmts.push(Stmt::Var {
                        name: tmp_v.clone(),
                        ty: Some(MTy::Vec(Box::new(buf_el.clone())).to_ast_type()),
                        value: Self::call_expr(line, "vec_new", vec![]),
                        line,
                    });
                    let pre_pipe = Pipeline::Single { src, stages: pre_stages, elem_ty: buf_el.clone(), is_pair2: None };
                    self.emit_pipeline(pre_pipe, None, line, out_stmts, &mut |_ctx, vals, _, stmts| {
                        stmts.push(Stmt::Discard(Self::call_expr(line, "vec_push", vec![Self::vexpr(line, &tmp_v), vals[0].clone()])));
                    });
                    let post_pipe = Pipeline::Single {
                        src: IterSrc::Vec { src: Self::vexpr(line, &tmp_v), elem_ty: buf_el.clone() },
                        stages: post_stages,
                        elem_ty,
                        is_pair2: None,
                    };
                    self.emit_pipeline(post_pipe, done_var, line, out_stmts, sink);
                    return;
                }

                // Option / Result single-shot loop (`while __once < 1 { __once = 1; match ... }`)
                if matches!(src, IterSrc::Option { .. } | IterSrc::Result { .. }) {
                    let mut prep = self.prepare_stages(&stages, line);
                    out_stmts.append(&mut prep.pre_stmts);
                    let once = self.fresh("once");
                    out_stmts.push(Stmt::Var { name: once.clone(), ty: None, value: Self::iexpr(line, 0), line });
                    let cond = Self::bin(line, BinOp::Lt, Self::vexpr(line, &once), Self::iexpr(line, 1));
                    let el_var = self.fresh("x");
                    let mut arm_body = Vec::new();
                    self.emit_stages_chain(&mut prep.state, vec![Self::vexpr(line, &el_var)], None, done_var, line, &mut arm_body, sink);
                    let (ok_pat, bad_pat, scrut) = match src {
                        IterSrc::Option { src, .. } => (
                            Pat::Variant { ty: String::new(), name: "Some".to_string(), binds: vec![el_var] },
                            Pat::Variant { ty: String::new(), name: "None".to_string(), binds: vec![] },
                            src,
                        ),
                        IterSrc::Result { src, .. } => (
                            Pat::Variant { ty: String::new(), name: "Ok".to_string(), binds: vec![el_var] },
                            Pat::Variant { ty: String::new(), name: "Err".to_string(), binds: vec!["_".to_string()] },
                            src,
                        ),
                        _ => unreachable!(),
                    };
                    let m = Self::ex(
                        line,
                        ExprKind::Match {
                            scrut: Box::new(scrut),
                            arms: vec![
                                Arm { pat: ok_pat, body: Self::ex(line, ExprKind::Block(Block { stmts: arm_body, tail: None })), line },
                                Arm { pat: bad_pat, body: Self::ex(line, ExprKind::Block(Block { stmts: vec![], tail: None })), line },
                            ],
                        },
                    );
                    let body = Block {
                        stmts: vec![
                            Stmt::SetVar { name: once.clone(), value: Self::iexpr(line, 1), line },
                            Stmt::Expr(m),
                        ],
                        tail: None,
                    };
                    out_stmts.push(Stmt::While { cond, body, line });
                    return;
                }

                // Canonical indexed loop (`Range`, `Vec`, `Slice`, `Bytes`, `SubSlice`, `Seq`, `Map*`)
                let (mut start_e, mut end_e, _) = self.compute_src_bounds(&src, line, out_stmts);
                let mut step_e = Self::iexpr(line, 1);
                let mut lead = 0usize;
                while lead < stages.len() {
                    match &stages[lead] {
                        IterStage::Skip(n_e) => {
                            let sk = self.fresh("sk");
                            out_stmts.push(Stmt::Let { name: sk.clone(), ty: None, value: n_e.clone(), line });
                            let add = Self::bin(line, BinOp::Add, start_e.clone(), Self::vexpr(line, &sk));
                            let clamped = Self::ex(
                                line,
                                ExprKind::If {
                                    cond: Box::new(Self::bin(line, BinOp::Lt, add.clone(), end_e.clone())),
                                    then: Block { stmts: vec![], tail: Some(Box::new(add)) },
                                    els: Some(Block { stmts: vec![], tail: Some(Box::new(end_e.clone())) }),
                                },
                            );
                            let next_s = Self::ex(
                                line,
                                ExprKind::If {
                                    cond: Box::new(Self::bin(line, BinOp::Gt, Self::vexpr(line, &sk), Self::iexpr(line, 0))),
                                    then: Block { stmts: vec![], tail: Some(Box::new(clamped)) },
                                    els: Some(Block { stmts: vec![], tail: Some(Box::new(start_e)) }),
                                },
                            );
                            let ns_var = self.fresh("start");
                            out_stmts.push(Stmt::Let { name: ns_var.clone(), ty: None, value: next_s, line });
                            start_e = Self::vexpr(line, &ns_var);
                            lead += 1;
                        }
                        IterStage::Take(n_e) if matches!(step_e.kind, ExprKind::Int(1, _)) => {
                            let tk = self.fresh("tk");
                            out_stmts.push(Stmt::Let { name: tk.clone(), ty: None, value: n_e.clone(), line });
                            let tk_nonneg = Self::ex(
                                line,
                                ExprKind::If {
                                    cond: Box::new(Self::bin(line, BinOp::Gt, Self::vexpr(line, &tk), Self::iexpr(line, 0))),
                                    then: Block { stmts: vec![], tail: Some(Box::new(Self::vexpr(line, &tk))) },
                                    els: Some(Block { stmts: vec![], tail: Some(Box::new(Self::iexpr(line, 0))) }),
                                },
                            );
                            let cand = Self::bin(line, BinOp::Add, start_e.clone(), tk_nonneg);
                            let min_end = Self::ex(
                                line,
                                ExprKind::If {
                                    cond: Box::new(Self::bin(line, BinOp::Lt, cand.clone(), end_e.clone())),
                                    then: Block { stmts: vec![], tail: Some(Box::new(cand)) },
                                    els: Some(Block { stmts: vec![], tail: Some(Box::new(end_e)) }),
                                },
                            );
                            let ne_var = self.fresh("end");
                            out_stmts.push(Stmt::Let { name: ne_var.clone(), ty: None, value: min_end, line });
                            end_e = Self::vexpr(line, &ne_var);
                            lead += 1;
                        }
                        IterStage::StepBy(s_e) if matches!(step_e.kind, ExprKind::Int(1, _)) => {
                            let sv = self.fresh("step");
                            out_stmts.push(Stmt::Let { name: sv.clone(), ty: None, value: s_e.clone(), line });
                            self.oob_trap_if(Self::bin(line, BinOp::Le, Self::vexpr(line, &sv), Self::iexpr(line, 0)), line, out_stmts);
                            step_e = Self::vexpr(line, &sv);
                            lead += 1;
                        }
                        _ => break,
                    }
                }

                let mut prep = self.prepare_stages(&stages[lead..], line);
                out_stmts.append(&mut prep.pre_stmts);

                let idx_var = self.fresh("i");
                out_stmts.push(Stmt::Var { name: idx_var.clone(), ty: None, value: start_e, line });
                let cond = Self::bin(line, BinOp::Lt, Self::vexpr(line, &idx_var), end_e);
                let mut body = Vec::new();
                let elem_expr = self.emit_src_elem(&src, Self::vexpr(line, &idx_var), line);
                let el_var = self.fresh("x");
                body.push(Stmt::Let { name: el_var.clone(), ty: None, value: elem_expr, line });
                body.push(Stmt::SetVar {
                    name: idx_var.clone(),
                    value: Self::bin(line, BinOp::Add, Self::vexpr(line, &idx_var), step_e),
                    line,
                });
                self.emit_stages_chain(&mut prep.state, vec![Self::vexpr(line, &el_var)], None, done_var, line, &mut body, sink);
                out_stmts.push(Stmt::While { cond, body: Block { stmts: body, tail: None }, line });
            }
            Pipeline::Chain { left, right, post_stages, .. } => {
                let dv = match done_var {
                    Some(d) => d.to_string(),
                    None => self.fresh("chd"),
                };
                if done_var.is_none() {
                    out_stmts.push(Stmt::Var { name: dv.clone(), ty: None, value: Self::ex(line, ExprKind::Bool(false)), line });
                }
                let mut prep = self.prepare_stages(&post_stages, line);
                out_stmts.append(&mut prep.pre_stmts);
                let mut left_state = prep.state.iter().map(Self::clone_stage_state).collect::<Vec<_>>();
                self.emit_pipeline(*left, Some(&dv), line, out_stmts, &mut |ctx, vals, sv, stmts| {
                    ctx.emit_stages_chain(&mut left_state, vals, sv, Some(&dv), line, stmts, sink);
                });
                let mut right_stmts = Vec::new();
                self.emit_pipeline(*right, Some(&dv), line, &mut right_stmts, &mut |ctx, vals, sv, stmts| {
                    ctx.emit_stages_chain(&mut prep.state, vals, sv, Some(&dv), line, stmts, sink);
                });
                out_stmts.push(Stmt::Expr(Self::ex(
                    line,
                    ExprKind::If {
                        cond: Box::new(Self::ex(line, ExprKind::Not(Box::new(Self::vexpr(line, &dv))))),
                        then: Block { stmts: right_stmts, tail: None },
                        els: None,
                    },
                )));
            }
            Pipeline::Zip { left, right, stages, a_ty, b_ty, .. } => {
                let mut prep = self.prepare_stages(&stages, line);
                out_stmts.append(&mut prep.pre_stmts);

                // Fast lockstep when both sides are random-access `Single` with only `Map`/`Inspect`/`Take`/`Skip`/`StepBy`
                let fast_ok = |p: &Pipeline| match p {
                    Pipeline::Single { src, stages, .. } => {
                        !matches!(src, IterSrc::Option { .. } | IterSrc::Result { .. })
                            && stages.iter().all(|s| matches!(s, IterStage::Map(..) | IterStage::Inspect(..) | IterStage::Take(..) | IterStage::Skip(..) | IterStage::StepBy(..)))
                    }
                    _ => false,
                };
                if fast_ok(&left) && fast_ok(&right) {
                    let Pipeline::Single { src: lsrc, stages: lstages, .. } = *left else { unreachable!() };
                    let Pipeline::Single { src: rsrc, stages: rstages, .. } = *right else { unreachable!() };
                    let lsrc = self.prep_src(lsrc, line, out_stmts);
                    let rsrc = self.prep_src(rsrc, line, out_stmts);
                    let (mut lstart, mut lend, _) = self.compute_src_bounds(&lsrc, line, out_stmts);
                    let (mut rstart, mut rend, _) = self.compute_src_bounds(&rsrc, line, out_stmts);
                    let mut lstep = Self::iexpr(line, 1);
                    let mut rstep = Self::iexpr(line, 1);
                    let mut l_after = Vec::new();
                    let mut r_after = Vec::new();
                    for s in lstages {
                        match s {
                            IterStage::Skip(n) => {
                                let ns = self.bin_clamp_skip(lstart, lend.clone(), n, line, out_stmts);
                                lstart = ns;
                            }
                            IterStage::Take(n) => {
                                lend = self.bin_clamp_take(lstart.clone(), lend, n, line, out_stmts);
                            }
                            IterStage::StepBy(st) => {
                                let sv = self.fresh("lstep");
                                out_stmts.push(Stmt::Let { name: sv.clone(), ty: None, value: st, line });
                                self.oob_trap_if(Self::bin(line, BinOp::Le, Self::vexpr(line, &sv), Self::iexpr(line, 0)), line, out_stmts);
                                lstep = Self::vexpr(line, &sv);
                            }
                            other => l_after.push(other),
                        }
                    }
                    for s in rstages {
                        match s {
                            IterStage::Skip(n) => {
                                let ns = self.bin_clamp_skip(rstart, rend.clone(), n, line, out_stmts);
                                rstart = ns;
                            }
                            IterStage::Take(n) => {
                                rend = self.bin_clamp_take(rstart.clone(), rend, n, line, out_stmts);
                            }
                            IterStage::StepBy(st) => {
                                let sv = self.fresh("rstep");
                                out_stmts.push(Stmt::Let { name: sv.clone(), ty: None, value: st, line });
                                self.oob_trap_if(Self::bin(line, BinOp::Le, Self::vexpr(line, &sv), Self::iexpr(line, 0)), line, out_stmts);
                                rstep = Self::vexpr(line, &sv);
                            }
                            other => r_after.push(other),
                        }
                    }
                    let li = self.fresh("zi");
                    let ri = self.fresh("zj");
                    out_stmts.push(Stmt::Var { name: li.clone(), ty: None, value: lstart, line });
                    out_stmts.push(Stmt::Var { name: ri.clone(), ty: None, value: rstart, line });
                    let cond = Self::bin(
                        line,
                        BinOp::And,
                        Self::bin(line, BinOp::Lt, Self::vexpr(line, &li), lend),
                        Self::bin(line, BinOp::Lt, Self::vexpr(line, &ri), rend),
                    );
                    let mut body = Vec::new();
                    let le = self.emit_src_elem(&lsrc, Self::vexpr(line, &li), line);
                    let re = self.emit_src_elem(&rsrc, Self::vexpr(line, &ri), line);
                    let lv = self.fresh("za");
                    let rv = self.fresh("zb");
                    body.push(Stmt::Let { name: lv.clone(), ty: None, value: le, line });
                    body.push(Stmt::Let { name: rv.clone(), ty: None, value: re, line });
                    body.push(Stmt::SetVar { name: li.clone(), value: Self::bin(line, BinOp::Add, Self::vexpr(line, &li), lstep), line });
                    body.push(Stmt::SetVar { name: ri.clone(), value: Self::bin(line, BinOp::Add, Self::vexpr(line, &ri), rstep), line });
                    let mut cur_a = Self::vexpr(line, &lv);
                    for s in l_after {
                        match s {
                            IterStage::Map(cb, _) => {
                                let res = self.inline_callable(&cb, &[cur_a], &[None], &[None], false, line);
                                let nm = self.fresh("zam");
                                body.push(Stmt::Let { name: nm.clone(), ty: None, value: res, line });
                                cur_a = Self::vexpr(line, &nm);
                            }
                            IterStage::Inspect(cb) => {
                                let res = self.inline_callable(&cb, &[cur_a.clone()], &[None], &[None], false, line);
                                body.push(Stmt::Discard(res));
                            }
                            _ => {}
                        }
                    }
                    let mut cur_b = Self::vexpr(line, &rv);
                    for s in r_after {
                        match s {
                            IterStage::Map(cb, _) => {
                                let res = self.inline_callable(&cb, &[cur_b], &[None], &[None], false, line);
                                let nm = self.fresh("zbm");
                                body.push(Stmt::Let { name: nm.clone(), ty: None, value: res, line });
                                cur_b = Self::vexpr(line, &nm);
                            }
                            IterStage::Inspect(cb) => {
                                let res = self.inline_callable(&cb, &[cur_b.clone()], &[None], &[None], false, line);
                                body.push(Stmt::Discard(res));
                            }
                            _ => {}
                        }
                    }
                    self.emit_stages_chain(&mut prep.state, vec![cur_a, cur_b], None, done_var, line, &mut body, sink);
                    out_stmts.push(Stmt::While { cond, body: Block { stmts: body, tail: None }, line });
                    return;
                }

                // General Zip: pull `right` into `Vec[B]` (if general/filtering) or incremental pull for `Single`
                let r_vec = self.fresh("zrv");
                out_stmts.push(Stmt::Var {
                    name: r_vec.clone(),
                    ty: Some(MTy::Vec(Box::new(b_ty.clone())).to_ast_type()),
                    value: Self::call_expr(line, "vec_new", vec![]),
                    line,
                });
                self.emit_pipeline(*right, None, line, out_stmts, &mut |_ctx, rvals, _, stmts| {
                    stmts.push(Stmt::Discard(Self::call_expr(line, "vec_push", vec![Self::vexpr(line, &r_vec), rvals[0].clone()])));
                });
                let r_idx = self.fresh("zri");
                let r_len = self.fresh("zrn");
                out_stmts.push(Stmt::Var { name: r_idx.clone(), ty: None, value: Self::iexpr(line, 0), line });
                out_stmts.push(Stmt::Let { name: r_len.clone(), ty: None, value: Self::call_expr(line, "vec_len", vec![Self::vexpr(line, &r_vec)]), line });
                let zd = match done_var {
                    Some(d) => d.to_string(),
                    None => self.fresh("zd"),
                };
                if done_var.is_none() {
                    out_stmts.push(Stmt::Var { name: zd.clone(), ty: None, value: Self::ex(line, ExprKind::Bool(false)), line });
                }
                let _ = a_ty;
                self.emit_pipeline(*left, Some(&zd), line, out_stmts, &mut |ctx, lvals, _, stmts| {
                    let mut brk = vec![
                        Stmt::SetVar { name: zd.clone(), value: Self::ex(line, ExprKind::Bool(true)), line },
                        Stmt::Break(line),
                    ];
                    let _ = &mut brk;
                    stmts.push(Stmt::Expr(Self::ex(
                        line,
                        ExprKind::If {
                            cond: Box::new(Self::bin(line, BinOp::Ge, Self::vexpr(line, &r_idx), Self::vexpr(line, &r_len))),
                            then: Block { stmts: brk, tail: None },
                            els: None,
                        },
                    )));
                    let rb = Self::ex(
                        line,
                        ExprKind::Index { base: Box::new(Self::vexpr(line, &r_vec)), index: Box::new(Self::vexpr(line, &r_idx)) },
                    );
                    let r_el = ctx.fresh("zrb");
                    stmts.push(Stmt::Let { name: r_el.clone(), ty: None, value: rb, line });
                    stmts.push(Stmt::SetVar {
                        name: r_idx.clone(),
                        value: Self::bin(line, BinOp::Add, Self::vexpr(line, &r_idx), Self::iexpr(line, 1)),
                        line,
                    });
                    ctx.emit_stages_chain(&mut prep.state, vec![lvals[0].clone(), Self::vexpr(line, &r_el)], None, Some(&zd), line, stmts, sink);
                });
            }
        }
    }

    fn bin_clamp_skip(&mut self, start: Expr, end: Expr, n_e: Expr, line: usize, out: &mut Vec<Stmt>) -> Expr {
        let sk = self.fresh("sk");
        out.push(Stmt::Let { name: sk.clone(), ty: None, value: n_e, line });
        let add = Self::bin(line, BinOp::Add, start.clone(), Self::vexpr(line, &sk));
        let clamped = Self::ex(
            line,
            ExprKind::If {
                cond: Box::new(Self::bin(line, BinOp::Lt, add.clone(), end.clone())),
                then: Block { stmts: vec![], tail: Some(Box::new(add)) },
                els: Some(Block { stmts: vec![], tail: Some(Box::new(end)) }),
            },
        );
        let ns = Self::ex(
            line,
            ExprKind::If {
                cond: Box::new(Self::bin(line, BinOp::Gt, Self::vexpr(line, &sk), Self::iexpr(line, 0))),
                then: Block { stmts: vec![], tail: Some(Box::new(clamped)) },
                els: Some(Block { stmts: vec![], tail: Some(Box::new(start)) }),
            },
        );
        let v = self.fresh("zs");
        out.push(Stmt::Let { name: v.clone(), ty: None, value: ns, line });
        Self::vexpr(line, &v)
    }

    fn bin_clamp_take(&mut self, start: Expr, end: Expr, n_e: Expr, line: usize, out: &mut Vec<Stmt>) -> Expr {
        let tk = self.fresh("tk");
        out.push(Stmt::Let { name: tk.clone(), ty: None, value: n_e, line });
        let nonneg = Self::ex(
            line,
            ExprKind::If {
                cond: Box::new(Self::bin(line, BinOp::Gt, Self::vexpr(line, &tk), Self::iexpr(line, 0))),
                then: Block { stmts: vec![], tail: Some(Box::new(Self::vexpr(line, &tk))) },
                els: Some(Block { stmts: vec![], tail: Some(Box::new(Self::iexpr(line, 0))) }),
            },
        );
        let cand = Self::bin(line, BinOp::Add, start, nonneg);
        let me = Self::ex(
            line,
            ExprKind::If {
                cond: Box::new(Self::bin(line, BinOp::Lt, cand.clone(), end.clone())),
                then: Block { stmts: vec![], tail: Some(Box::new(cand)) },
                els: Some(Block { stmts: vec![], tail: Some(Box::new(end)) }),
            },
        );
        let v = self.fresh("ze");
        out.push(Stmt::Let { name: v.clone(), ty: None, value: me, line });
        Self::vexpr(line, &v)
    }

    fn emit_lt_expr(&mut self, ty: &MTy, a: Expr, b: Expr, line: usize) -> Expr {
        match ty {
            MTy::Bool => Self::bin(
                line,
                BinOp::And,
                Self::ex(line, ExprKind::Not(Box::new(a))),
                b,
            ),
            MTy::Str => {
                self.need_str_lt = true;
                Self::call_expr(line, "__iter_str_lt", vec![a, b])
            }
            MTy::Named(tn) if self.cat.ord_impls.contains_key(tn) => {
                Self::call_expr(line, &self.cat.ord_impls[tn], vec![a, b])
            }
            _ => Self::bin(line, BinOp::Lt, a, b),
        }
    }

    fn key_encode_bytes(&mut self, k_ty: &MTy, k: Expr, line: usize, stmts: &mut Vec<Stmt>) -> Expr {
        match k_ty {
            MTy::Str => Self::call_expr(line, "bytes_from_str", vec![k]),
            MTy::Bytes => k,
            MTy::Named(tn) if self.cat.encode_impls.contains_key(tn) => {
                let kb = self.fresh("kb");
                stmts.push(Stmt::Var {
                    name: kb.clone(),
                    ty: Some(Type { name: "Bytes".to_string(), args: vec![], source: None, region: None }),
                    value: Self::call_expr(line, "bytes_with_cap", vec![Self::iexpr(line, 16)]),
                    line,
                });
                stmts.push(Stmt::Expr(Self::call_expr(line, &self.cat.encode_impls[tn], vec![k, Self::vexpr(line, &kb)])));
                Self::vexpr(line, &kb)
            }
            _ => {
                let kb = self.fresh("kb");
                stmts.push(Stmt::Var {
                    name: kb.clone(),
                    ty: Some(Type { name: "Bytes".to_string(), args: vec![], source: None, region: None }),
                    value: Self::call_expr(line, "bytes_with_cap", vec![Self::iexpr(line, 8)]),
                    line,
                });
                stmts.push(Stmt::Expr(Self::call_expr(line, "bytes_push_be", vec![Self::vexpr(line, &kb), Self::iexpr(line, 8), self.key_to_int_expr(k_ty, k, line)])));
                Self::vexpr(line, &kb)
            }
        }
    }

    fn key_to_int_expr(&self, k_ty: &MTy, k: Expr, line: usize) -> Expr {
        match k_ty {
            MTy::Bool => Self::ex(
                line,
                ExprKind::If {
                    cond: Box::new(k),
                    then: Block { stmts: vec![], tail: Some(Box::new(Self::iexpr(line, 1))) },
                    els: Some(Block { stmts: vec![], tail: Some(Box::new(Self::iexpr(line, 0))) }),
                },
            ),
            MTy::Width(_) => Self::call_expr(line, "widen", vec![k]),
            _ => k,
        }
    }

    fn is_int_like_key(k_ty: &MTy) -> bool {
        matches!(k_ty, MTy::Int | MTy::Bool | MTy::Width(_))
    }

    fn emit_hint_cap(&mut self, hint: &SizeHint, line: usize, out: &mut Vec<Stmt>) -> Expr {
        let cap_e = match hint {
            SizeHint::Exact(n) | SizeHint::AtMost(n) => {
                let c1 = Self::ex(
                    line,
                    ExprKind::If {
                        cond: Box::new(Self::bin(line, BinOp::Gt, n.clone(), Self::iexpr(line, 4096))),
                        then: Block { stmts: vec![], tail: Some(Box::new(Self::iexpr(line, 4096))) },
                        els: Some(Block { stmts: vec![], tail: Some(Box::new(n.clone())) }),
                    },
                );
                let cv = self.fresh("hcap");
                out.push(Stmt::Let { name: cv.clone(), ty: None, value: c1, line });
                Self::ex(
                    line,
                    ExprKind::If {
                        cond: Box::new(Self::bin(line, BinOp::Lt, Self::vexpr(line, &cv), Self::iexpr(line, 8))),
                        then: Block { stmts: vec![], tail: Some(Box::new(Self::iexpr(line, 8))) },
                        els: Some(Block { stmts: vec![], tail: Some(Box::new(Self::vexpr(line, &cv))) }),
                    },
                )
            }
            SizeHint::Unknown => Self::iexpr(line, 8),
        };
        let cv = self.fresh("cap");
        out.push(Stmt::Let { name: cv.clone(), ty: None, value: cap_e, line });
        Self::vexpr(line, &cv)
    }

    fn lower_consumer(&mut self, pipe: Pipeline, op: &str, args: &[Expr], line: usize) -> Option<Expr> {
        let mut out_stmts = Vec::new();
        let elem_ty = pipe.elem_ty();
        let pair2 = pipe.pair2();
        let (pipe, hint) = self.estimate_hint(&pipe, line, &mut out_stmts);

        let val_expr_of = |ctx: &mut FuseCtx<'a>, vals: &[Expr], stmts: &mut Vec<Stmt>| -> Expr {
            if let Some((a_ty, b_ty)) = &pair2 {
                if vals.len() == 2 {
                    let sname = MTy::pair_struct_name(a_ty, b_ty);
                    ctx.synth_pairs.entry(sname.clone()).or_insert((a_ty.clone(), b_ty.clone()));
                    let tmp = ctx.fresh("pr");
                    stmts.push(Stmt::Let {
                        name: tmp.clone(),
                        ty: None,
                        value: Self::ex(
                            line,
                            ExprKind::StructLit {
                                name: sname,
                                fields: vec![("first".to_string(), vals[0].clone()), ("second".to_string(), vals[1].clone())],
                            },
                        ),
                        line,
                    });
                    return Self::vexpr(line, &tmp);
                }
            }
            vals[0].clone()
        };

        let tail_expr: Expr = match op {
            "count" => {
                let cnt = self.fresh("cnt");
                out_stmts.push(Stmt::Var { name: cnt.clone(), ty: None, value: Self::iexpr(line, 0), line });
                self.emit_pipeline(pipe, None, line, &mut out_stmts, &mut |_ctx, _, _, stmts| {
                    stmts.push(Stmt::SetVar {
                        name: cnt.clone(),
                        value: Self::bin(line, BinOp::Add, Self::vexpr(line, &cnt), Self::iexpr(line, 1)),
                        line,
                    });
                });
                Self::vexpr(line, &cnt)
            }
            "sum" | "product" => {
                let acc = self.fresh("acc");
                let is_prod = op == "product";
                let init = if elem_ty == MTy::Float {
                    Self::ex(line, ExprKind::Float(if is_prod { 1.0 } else { 0.0 }))
                } else {
                    Self::iexpr(line, if is_prod { 1 } else { 0 })
                };
                let ty_ann = (elem_ty != MTy::Unknown).then(|| elem_ty.to_ast_type());
                out_stmts.push(Stmt::Var { name: acc.clone(), ty: ty_ann, value: init, line });
                let binop = if is_prod { BinOp::Mul } else { BinOp::Add };
                self.emit_pipeline(pipe, None, line, &mut out_stmts, &mut |_ctx, vals, _, stmts| {
                    stmts.push(Stmt::SetVar {
                        name: acc.clone(),
                        value: Self::bin(line, binop, Self::vexpr(line, &acc), vals[0].clone()),
                        line,
                    });
                });
                Self::vexpr(line, &acc)
            }
            "for_each" => {
                let cb = args[0].clone();
                self.emit_pipeline(pipe, None, line, &mut out_stmts, &mut |ctx, vals, sv, stmts| {
                    let call = ctx.inline_callable(&cb, &vals, &[sv, None], &[None, None], false, line);
                    stmts.push(Stmt::Discard(call));
                });
                Self::ex(line, ExprKind::Block(Block { stmts: vec![], tail: None }))
            }
            "fold" => {
                let acc = self.fresh("acc");
                let acc_ty = self.infer_ty(&args[0]);
                out_stmts.push(Stmt::Var {
                    name: acc.clone(),
                    ty: (acc_ty != MTy::Unknown).then(|| acc_ty.to_ast_type()),
                    value: args[0].clone(),
                    line,
                });
                let cb = args[1].clone();
                self.emit_pipeline(pipe, None, line, &mut out_stmts, &mut |ctx, vals, sv, stmts| {
                    let mut cargs = vec![Self::vexpr(line, &acc)];
                    cargs.extend(vals);
                    let nxt = ctx.inline_callable(&cb, &cargs, &[None, sv, None], &[None, None, None], false, line);
                    stmts.push(Stmt::SetVar { name: acc.clone(), value: nxt, line });
                });
                Self::vexpr(line, &acc)
            }
            "reduce" => {
                let acc = self.fresh("red");
                out_stmts.push(Stmt::Var {
                    name: acc.clone(),
                    ty: (elem_ty != MTy::Unknown).then(|| MTy::Option(Box::new(elem_ty.clone())).to_ast_type()),
                    value: Self::call_expr(line, "None", vec![]),
                    line,
                });
                let cb = args[0].clone();
                self.emit_pipeline(pipe, None, line, &mut out_stmts, &mut |ctx, vals, _, stmts| {
                    let prev = ctx.fresh("rp");
                    let nxt = ctx.inline_callable(&cb, &[Self::vexpr(line, &prev), vals[0].clone()], &[None, None], &[None, None], false, line);
                    let m = Self::ex(
                        line,
                        ExprKind::Match {
                            scrut: Box::new(Self::vexpr(line, &acc)),
                            arms: vec![
                                Arm {
                                    pat: Pat::Variant { ty: String::new(), name: "None".to_string(), binds: vec![] },
                                    body: Self::ex(
                                        line,
                                        ExprKind::Block(Block {
                                            stmts: vec![Stmt::SetVar {
                                                name: acc.clone(),
                                                value: Self::call_expr(line, "Some", vec![vals[0].clone()]),
                                                line,
                                            }],
                                            tail: None,
                                        }),
                                    ),
                                    line,
                                },
                                Arm {
                                    pat: Pat::Variant { ty: String::new(), name: "Some".to_string(), binds: vec![prev] },
                                    body: Self::ex(
                                        line,
                                        ExprKind::Block(Block {
                                            stmts: vec![Stmt::SetVar {
                                                name: acc.clone(),
                                                value: Self::call_expr(line, "Some", vec![nxt]),
                                                line,
                                            }],
                                            tail: None,
                                        }),
                                    ),
                                    line,
                                },
                            ],
                        },
                    );
                    stmts.push(Stmt::Expr(m));
                });
                Self::vexpr(line, &acc)
            }
            "try_fold" | "try_fold_ctx" => {
                let is_ctx = op == "try_fold_ctx";
                let acc = self.fresh("acc");
                let err_v = self.fresh("err");
                let done_v = self.fresh("done");
                let acc_ty = self.infer_ty(&args[0]);
                let cb = if is_ctx { args[2].clone() } else { args[1].clone() };
                let cb_params = match &pair2 {
                    Some((a, b)) => {
                        if is_ctx {
                            vec![self.infer_ty(&args[1]), acc_ty.clone(), a.clone(), b.clone()]
                        } else {
                            vec![acc_ty.clone(), a.clone(), b.clone()]
                        }
                    }
                    None => {
                        if is_ctx {
                            vec![self.infer_ty(&args[1]), acc_ty.clone(), elem_ty.clone()]
                        } else {
                            vec![acc_ty.clone(), elem_ty.clone()]
                        }
                    }
                };
                let err_ty = match infer_cb_ret_in(self.cat, &self.vars, &cb, &cb_params) {
                    MTy::Result(er, _) => *er,
                    _ => MTy::Unknown,
                };
                let effective_err = if err_ty != MTy::Unknown {
                    err_ty
                } else if let Some(ee) = &self.expected_err {
                    ee.clone()
                } else if is_ctx {
                    MTy::Named("CtxErr".to_string())
                } else {
                    MTy::Unknown
                };
                out_stmts.push(Stmt::Var {
                    name: acc.clone(),
                    ty: (acc_ty != MTy::Unknown).then(|| acc_ty.to_ast_type()),
                    value: args[0].clone(),
                    line,
                });
                out_stmts.push(Stmt::Var {
                    name: err_v.clone(),
                    ty: (effective_err != MTy::Unknown).then(|| MTy::Option(Box::new(effective_err.clone())).to_ast_type()),
                    value: Self::call_expr(line, "None", vec![]),
                    line,
                });
                out_stmts.push(Stmt::Var { name: done_v.clone(), ty: None, value: Self::ex(line, ExprKind::Bool(false)), line });
                let ctx_expr = if is_ctx { Some(args[1].clone()) } else { None };
                self.emit_pipeline(pipe, Some(&done_v), line, &mut out_stmts, &mut |ctx, vals, sv, stmts| {
                    if let Some(cx) = &ctx_expr {
                        let ce = ctx.fresh("ce");
                        let converted = match &effective_err {
                            MTy::Named(n) if n == "CtxErr" => Self::vexpr(line, &ce),
                            MTy::Named(n) => match ctx.cat.convert_impls.get(&("CtxErr".to_string(), n.clone())) {
                                Some(cfn) => Self::call_expr(line, cfn, vec![Self::vexpr(line, &ce)]),
                                None => Self::vexpr(line, &ce),
                            },
                            _ => Self::vexpr(line, &ce),
                        };
                        let chk = Self::call_expr(line, "ctx_check", vec![cx.clone()]);
                        stmts.push(Stmt::Expr(Self::ex(
                            line,
                            ExprKind::Match {
                                scrut: Box::new(chk),
                                arms: vec![
                                    Arm {
                                        pat: Pat::Variant { ty: String::new(), name: "Err".to_string(), binds: vec![ce] },
                                        body: Self::ex(
                                            line,
                                            ExprKind::Block(Block {
                                                stmts: vec![
                                                    Stmt::SetVar { name: err_v.clone(), value: Self::call_expr(line, "Some", vec![converted]), line },
                                                    Stmt::SetVar { name: done_v.clone(), value: Self::ex(line, ExprKind::Bool(true)), line },
                                                    Stmt::Break(line),
                                                ],
                                                tail: None,
                                            }),
                                        ),
                                        line,
                                    },
                                    Arm {
                                        pat: Pat::Variant { ty: String::new(), name: "Ok".to_string(), binds: vec!["_".to_string()] },
                                        body: Self::ex(line, ExprKind::Block(Block { stmts: vec![], tail: None })),
                                        line,
                                    },
                                ],
                            },
                        )));
                    }
                    let mut cargs = Vec::new();
                    if let Some(cx) = &ctx_expr {
                        cargs.push(cx.clone());
                    }
                    cargs.push(Self::vexpr(line, &acc));
                    cargs.extend(vals);
                    let svs = if is_ctx { vec![None, None, sv, None] } else { vec![None, sv, None] };
                    let vps = vec![None; cargs.len()];
                    let step_res = ctx.inline_callable(&cb, &cargs, &svs, &vps, true, line);
                    let sr_v = ctx.fresh("sr");
                    let sr_ty = (effective_err != MTy::Unknown && acc_ty != MTy::Unknown)
                        .then(|| MTy::Result(Box::new(effective_err.clone()), Box::new(acc_ty.clone())).to_ast_type());
                    stmts.push(Stmt::Let { name: sr_v.clone(), ty: sr_ty, value: step_res, line });
                    let okv = ctx.fresh("ok");
                    let ev = ctx.fresh("ev");
                    stmts.push(Stmt::Expr(Self::ex(
                        line,
                        ExprKind::Match {
                            scrut: Box::new(Self::vexpr(line, &sr_v)),
                            arms: vec![
                                Arm {
                                    pat: Pat::Variant { ty: String::new(), name: "Ok".to_string(), binds: vec![okv.clone()] },
                                    body: Self::ex(
                                        line,
                                        ExprKind::Block(Block {
                                            stmts: vec![Stmt::SetVar { name: acc.clone(), value: Self::vexpr(line, &okv), line }],
                                            tail: None,
                                        }),
                                    ),
                                    line,
                                },
                                Arm {
                                    pat: Pat::Variant { ty: String::new(), name: "Err".to_string(), binds: vec![ev.clone()] },
                                    body: Self::ex(
                                        line,
                                        ExprKind::Block(Block {
                                            stmts: vec![
                                                Stmt::SetVar { name: err_v.clone(), value: Self::call_expr(line, "Some", vec![Self::vexpr(line, &ev)]), line },
                                                Stmt::SetVar { name: done_v.clone(), value: Self::ex(line, ExprKind::Bool(true)), line },
                                                Stmt::Break(line),
                                            ],
                                            tail: None,
                                        }),
                                    ),
                                    line,
                                },
                            ],
                        },
                    )));
                });
                let ev_fin = self.fresh("ef");
                Self::ex(
                    line,
                    ExprKind::Match {
                        scrut: Box::new(Self::vexpr(line, &err_v)),
                        arms: vec![
                            Arm {
                                pat: Pat::Variant { ty: String::new(), name: "Some".to_string(), binds: vec![ev_fin.clone()] },
                                body: Self::call_expr(line, "Err", vec![Self::vexpr(line, &ev_fin)]),
                                line,
                            },
                            Arm {
                                pat: Pat::Variant { ty: String::new(), name: "None".to_string(), binds: vec![] },
                                body: Self::call_expr(line, "Ok", vec![Self::vexpr(line, &acc)]),
                                line,
                            },
                        ],
                    },
                )
            }
            "try_reduce" => {
                let acc = self.fresh("tred");
                let err_v = self.fresh("err");
                let done_v = self.fresh("done");
                let cb = args[0].clone();
                let err_ty = match infer_cb_ret_in(self.cat, &self.vars, &cb, &[elem_ty.clone(), elem_ty.clone()]) {
                    MTy::Result(er, _) => *er,
                    _ => MTy::Unknown,
                };
                let effective_err = if err_ty != MTy::Unknown {
                    err_ty
                } else if let Some(ee) = &self.expected_err {
                    ee.clone()
                } else {
                    MTy::Unknown
                };
                out_stmts.push(Stmt::Var {
                    name: acc.clone(),
                    ty: (elem_ty != MTy::Unknown).then(|| MTy::Option(Box::new(elem_ty.clone())).to_ast_type()),
                    value: Self::call_expr(line, "None", vec![]),
                    line,
                });
                out_stmts.push(Stmt::Var {
                    name: err_v.clone(),
                    ty: (effective_err != MTy::Unknown).then(|| MTy::Option(Box::new(effective_err.clone())).to_ast_type()),
                    value: Self::call_expr(line, "None", vec![]),
                    line,
                });
                out_stmts.push(Stmt::Var { name: done_v.clone(), ty: None, value: Self::ex(line, ExprKind::Bool(false)), line });
                self.emit_pipeline(pipe, Some(&done_v), line, &mut out_stmts, &mut |ctx, vals, _, stmts| {
                    let prev = ctx.fresh("tp");
                    let okv = ctx.fresh("ok");
                    let ev = ctx.fresh("ev");
                    let step = ctx.inline_callable(&cb, &[Self::vexpr(line, &prev), vals[0].clone()], &[None, None], &[None, None], true, line);
                    let sr_v = ctx.fresh("sr");
                    let sr_ty = (effective_err != MTy::Unknown && elem_ty != MTy::Unknown)
                        .then(|| MTy::Result(Box::new(effective_err.clone()), Box::new(elem_ty.clone())).to_ast_type());
                    let inner_m = Self::ex(
                        line,
                        ExprKind::Match {
                            scrut: Box::new(Self::vexpr(line, &sr_v)),
                            arms: vec![
                                Arm {
                                    pat: Pat::Variant { ty: String::new(), name: "Ok".to_string(), binds: vec![okv.clone()] },
                                    body: Self::ex(
                                        line,
                                        ExprKind::Block(Block {
                                            stmts: vec![Stmt::SetVar { name: acc.clone(), value: Self::call_expr(line, "Some", vec![Self::vexpr(line, &okv)]), line }],
                                            tail: None,
                                        }),
                                    ),
                                    line,
                                },
                                Arm {
                                    pat: Pat::Variant { ty: String::new(), name: "Err".to_string(), binds: vec![ev.clone()] },
                                    body: Self::ex(
                                        line,
                                        ExprKind::Block(Block {
                                            stmts: vec![
                                                Stmt::SetVar { name: err_v.clone(), value: Self::call_expr(line, "Some", vec![Self::vexpr(line, &ev)]), line },
                                                Stmt::SetVar { name: done_v.clone(), value: Self::ex(line, ExprKind::Bool(true)), line },
                                                Stmt::Break(line),
                                            ],
                                            tail: None,
                                        }),
                                    ),
                                    line,
                                },
                            ],
                        },
                    );
                    stmts.push(Stmt::Expr(Self::ex(
                        line,
                        ExprKind::Match {
                            scrut: Box::new(Self::vexpr(line, &acc)),
                            arms: vec![
                                Arm {
                                    pat: Pat::Variant { ty: String::new(), name: "None".to_string(), binds: vec![] },
                                    body: Self::ex(
                                        line,
                                        ExprKind::Block(Block {
                                            stmts: vec![Stmt::SetVar { name: acc.clone(), value: Self::call_expr(line, "Some", vec![vals[0].clone()]), line }],
                                            tail: None,
                                        }),
                                    ),
                                    line,
                                },
                                Arm {
                                    pat: Pat::Variant { ty: String::new(), name: "Some".to_string(), binds: vec![prev] },
                                    body: Self::ex(
                                        line,
                                        ExprKind::Block(Block {
                                            stmts: vec![Stmt::Let { name: sr_v.clone(), ty: sr_ty, value: step, line }],
                                            tail: Some(Box::new(inner_m)),
                                        }),
                                    ),
                                    line,
                                },
                            ],
                        },
                    )));
                });
                let ev_fin = self.fresh("ef");
                Self::ex(
                    line,
                    ExprKind::Match {
                        scrut: Box::new(Self::vexpr(line, &err_v)),
                        arms: vec![
                            Arm {
                                pat: Pat::Variant { ty: String::new(), name: "Some".to_string(), binds: vec![ev_fin.clone()] },
                                body: Self::call_expr(line, "Err", vec![Self::vexpr(line, &ev_fin)]),
                                line,
                            },
                            Arm {
                                pat: Pat::Variant { ty: String::new(), name: "None".to_string(), binds: vec![] },
                                body: Self::call_expr(line, "Ok", vec![Self::vexpr(line, &acc)]),
                                line,
                            },
                        ],
                    },
                )
            }
            "try_for_each" => {
                let err_v = self.fresh("err");
                let done_v = self.fresh("done");
                let cb = args[0].clone();
                let cb_p = match &pair2 {
                    Some((a, b)) => vec![a.clone(), b.clone()],
                    None => vec![elem_ty.clone()],
                };
                let err_ty = match infer_cb_ret_in(self.cat, &self.vars, &cb, &cb_p) {
                    MTy::Result(er, _) => *er,
                    _ => MTy::Unknown,
                };
                let effective_err = if err_ty != MTy::Unknown {
                    err_ty
                } else if let Some(ee) = &self.expected_err {
                    ee.clone()
                } else {
                    MTy::Unknown
                };
                out_stmts.push(Stmt::Var {
                    name: err_v.clone(),
                    ty: (effective_err != MTy::Unknown).then(|| MTy::Option(Box::new(effective_err.clone())).to_ast_type()),
                    value: Self::call_expr(line, "None", vec![]),
                    line,
                });
                out_stmts.push(Stmt::Var { name: done_v.clone(), ty: None, value: Self::ex(line, ExprKind::Bool(false)), line });
                self.emit_pipeline(pipe, Some(&done_v), line, &mut out_stmts, &mut |ctx, vals, sv, stmts| {
                    let step = ctx.inline_callable(&cb, &vals, &[sv, None], &[None, None], true, line);
                    let sr_v = ctx.fresh("sr");
                    let sr_ty = (effective_err != MTy::Unknown)
                        .then(|| MTy::Result(Box::new(effective_err.clone()), Box::new(MTy::Unit)).to_ast_type());
                    stmts.push(Stmt::Let { name: sr_v.clone(), ty: sr_ty, value: step, line });
                    let ev = ctx.fresh("ev");
                    stmts.push(Stmt::Expr(Self::ex(
                        line,
                        ExprKind::Match {
                            scrut: Box::new(Self::vexpr(line, &sr_v)),
                            arms: vec![
                                Arm {
                                    pat: Pat::Variant { ty: String::new(), name: "Ok".to_string(), binds: vec!["_".to_string()] },
                                    body: Self::ex(line, ExprKind::Block(Block { stmts: vec![], tail: None })),
                                    line,
                                },
                                Arm {
                                    pat: Pat::Variant { ty: String::new(), name: "Err".to_string(), binds: vec![ev.clone()] },
                                    body: Self::ex(
                                        line,
                                        ExprKind::Block(Block {
                                            stmts: vec![
                                                Stmt::SetVar { name: err_v.clone(), value: Self::call_expr(line, "Some", vec![Self::vexpr(line, &ev)]), line },
                                                Stmt::SetVar { name: done_v.clone(), value: Self::ex(line, ExprKind::Bool(true)), line },
                                                Stmt::Break(line),
                                            ],
                                            tail: None,
                                        }),
                                    ),
                                    line,
                                },
                            ],
                        },
                    )));
                });
                let ev_fin = self.fresh("ef");
                Self::ex(
                    line,
                    ExprKind::Match {
                        scrut: Box::new(Self::vexpr(line, &err_v)),
                        arms: vec![
                            Arm {
                                pat: Pat::Variant { ty: String::new(), name: "Some".to_string(), binds: vec![ev_fin.clone()] },
                                body: Self::call_expr(line, "Err", vec![Self::vexpr(line, &ev_fin)]),
                                line,
                            },
                            Arm {
                                pat: Pat::Variant { ty: String::new(), name: "None".to_string(), binds: vec![] },
                                body: Self::call_expr(line, "Ok", vec![Self::ex(line, ExprKind::Block(Block { stmts: vec![], tail: None }))]),
                                line,
                            },
                        ],
                    },
                )
            }
            "min" | "max" => {
                let best = self.fresh("best");
                let is_max = op == "max";
                out_stmts.push(Stmt::Var {
                    name: best.clone(),
                    ty: (elem_ty != MTy::Unknown).then(|| MTy::Option(Box::new(elem_ty.clone())).to_ast_type()),
                    value: Self::call_expr(line, "None", vec![]),
                    line,
                });
                self.emit_pipeline(pipe, None, line, &mut out_stmts, &mut |ctx, vals, _, stmts| {
                    let bv = ctx.fresh("bv");
                    let cmp = if is_max {
                        ctx.emit_lt_expr(&elem_ty, Self::vexpr(line, &bv), vals[0].clone(), line)
                    } else {
                        ctx.emit_lt_expr(&elem_ty, vals[0].clone(), Self::vexpr(line, &bv), line)
                    };
                    let upd = Self::ex(
                        line,
                        ExprKind::If {
                            cond: Box::new(cmp),
                            then: Block {
                                stmts: vec![Stmt::SetVar { name: best.clone(), value: Self::call_expr(line, "Some", vec![vals[0].clone()]), line }],
                                tail: None,
                            },
                            els: None,
                        },
                    );
                    stmts.push(Stmt::Expr(Self::ex(
                        line,
                        ExprKind::Match {
                            scrut: Box::new(Self::vexpr(line, &best)),
                            arms: vec![
                                Arm {
                                    pat: Pat::Variant { ty: String::new(), name: "None".to_string(), binds: vec![] },
                                    body: Self::ex(
                                        line,
                                        ExprKind::Block(Block {
                                            stmts: vec![Stmt::SetVar { name: best.clone(), value: Self::call_expr(line, "Some", vec![vals[0].clone()]), line }],
                                            tail: None,
                                        }),
                                    ),
                                    line,
                                },
                                Arm {
                                    pat: Pat::Variant { ty: String::new(), name: "Some".to_string(), binds: vec![bv] },
                                    body: upd,
                                    line,
                                },
                            ],
                        },
                    )));
                });
                Self::vexpr(line, &best)
            }
            "min_by_key" | "max_by_key" => {
                let is_max = op == "max_by_key";
                let cb = args[0].clone();
                let k_ty = infer_cb_ret_in(self.cat, &self.vars, &cb, &[elem_ty.clone()]);
                let best_v = self.fresh("bv");
                let best_k = self.fresh("bk");
                out_stmts.push(Stmt::Var {
                    name: best_v.clone(),
                    ty: (elem_ty != MTy::Unknown).then(|| MTy::Option(Box::new(elem_ty.clone())).to_ast_type()),
                    value: Self::call_expr(line, "None", vec![]),
                    line,
                });
                out_stmts.push(Stmt::Var {
                    name: best_k.clone(),
                    ty: (k_ty != MTy::Unknown).then(|| MTy::Option(Box::new(k_ty.clone())).to_ast_type()),
                    value: Self::call_expr(line, "None", vec![]),
                    line,
                });
                self.emit_pipeline(pipe, None, line, &mut out_stmts, &mut |ctx, vals, sv, stmts| {
                    let kv = ctx.fresh("k");
                    let ke = ctx.inline_callable(&cb, &vals, &[sv], &[None], false, line);
                    stmts.push(Stmt::Let { name: kv.clone(), ty: None, value: ke, line });
                    let cur_bk = ctx.fresh("cbk");
                    let cmp = if is_max {
                        ctx.emit_lt_expr(&k_ty, Self::vexpr(line, &cur_bk), Self::vexpr(line, &kv), line)
                    } else {
                        ctx.emit_lt_expr(&k_ty, Self::vexpr(line, &kv), Self::vexpr(line, &cur_bk), line)
                    };
                    let upd = Self::ex(
                        line,
                        ExprKind::If {
                            cond: Box::new(cmp),
                            then: Block {
                                stmts: vec![
                                    Stmt::SetVar { name: best_k.clone(), value: Self::call_expr(line, "Some", vec![Self::vexpr(line, &kv)]), line },
                                    Stmt::SetVar { name: best_v.clone(), value: Self::call_expr(line, "Some", vec![vals[0].clone()]), line },
                                ],
                                tail: None,
                            },
                            els: None,
                        },
                    );
                    stmts.push(Stmt::Expr(Self::ex(
                        line,
                        ExprKind::Match {
                            scrut: Box::new(Self::vexpr(line, &best_k)),
                            arms: vec![
                                Arm {
                                    pat: Pat::Variant { ty: String::new(), name: "None".to_string(), binds: vec![] },
                                    body: Self::ex(
                                        line,
                                        ExprKind::Block(Block {
                                            stmts: vec![
                                                Stmt::SetVar { name: best_k.clone(), value: Self::call_expr(line, "Some", vec![Self::vexpr(line, &kv)]), line },
                                                Stmt::SetVar { name: best_v.clone(), value: Self::call_expr(line, "Some", vec![vals[0].clone()]), line },
                                            ],
                                            tail: None,
                                        }),
                                    ),
                                    line,
                                },
                                Arm {
                                    pat: Pat::Variant { ty: String::new(), name: "Some".to_string(), binds: vec![cur_bk] },
                                    body: upd,
                                    line,
                                },
                            ],
                        },
                    )));
                });
                Self::vexpr(line, &best_v)
            }
            "find" => {
                let res_ty = match &pair2 {
                    Some((a, b)) => MTy::Option(Box::new(MTy::Pair(Box::new(a.clone()), Box::new(b.clone())))),
                    None => MTy::Option(Box::new(elem_ty.clone())),
                };
                let res = self.fresh("found");
                let done_v = self.fresh("done");
                out_stmts.push(Stmt::Var {
                    name: res.clone(),
                    ty: (elem_ty != MTy::Unknown).then(|| res_ty.to_ast_type()),
                    value: Self::call_expr(line, "None", vec![]),
                    line,
                });
                out_stmts.push(Stmt::Var { name: done_v.clone(), ty: None, value: Self::ex(line, ExprKind::Bool(false)), line });
                let cb = args[0].clone();
                self.emit_pipeline(pipe, Some(&done_v), line, &mut out_stmts, &mut |ctx, vals, sv, stmts| {
                    let cond = ctx.inline_callable(&cb, &vals, &[sv, None], &[None, None], false, line);
                    let mut hit_stmts = Vec::new();
                    let val_e = val_expr_of(ctx, &vals, &mut hit_stmts);
                    hit_stmts.push(Stmt::SetVar { name: res.clone(), value: Self::call_expr(line, "Some", vec![val_e]), line });
                    hit_stmts.push(Stmt::SetVar { name: done_v.clone(), value: Self::ex(line, ExprKind::Bool(true)), line });
                    hit_stmts.push(Stmt::Break(line));
                    stmts.push(Stmt::Expr(Self::ex(
                        line,
                        ExprKind::If {
                            cond: Box::new(cond),
                            then: Block { stmts: hit_stmts, tail: None },
                            els: None,
                        },
                    )));
                });
                Self::vexpr(line, &res)
            }
            "find_map" => {
                let cb = args[0].clone();
                let cb_p = match &pair2 {
                    Some((a, b)) => vec![a.clone(), b.clone()],
                    None => vec![elem_ty.clone()],
                };
                let ret_ty = infer_cb_ret_in(self.cat, &self.vars, &cb, &cb_p);
                let res = self.fresh("fmres");
                let done_v = self.fresh("done");
                out_stmts.push(Stmt::Var {
                    name: res.clone(),
                    ty: (ret_ty != MTy::Unknown).then(|| ret_ty.to_ast_type()),
                    value: Self::call_expr(line, "None", vec![]),
                    line,
                });
                out_stmts.push(Stmt::Var { name: done_v.clone(), ty: None, value: Self::ex(line, ExprKind::Bool(false)), line });
                self.emit_pipeline(pipe, Some(&done_v), line, &mut out_stmts, &mut |ctx, vals, sv, stmts| {
                    let opt = ctx.inline_callable(&cb, &vals, &[sv, None], &[None, None], false, line);
                    let y = ctx.fresh("fmy");
                    stmts.push(Stmt::Expr(Self::ex(
                        line,
                        ExprKind::Match {
                            scrut: Box::new(opt),
                            arms: vec![
                                Arm {
                                    pat: Pat::Variant { ty: String::new(), name: "Some".to_string(), binds: vec![y.clone()] },
                                    body: Self::ex(
                                        line,
                                        ExprKind::Block(Block {
                                            stmts: vec![
                                                Stmt::SetVar { name: res.clone(), value: Self::call_expr(line, "Some", vec![Self::vexpr(line, &y)]), line },
                                                Stmt::SetVar { name: done_v.clone(), value: Self::ex(line, ExprKind::Bool(true)), line },
                                                Stmt::Break(line),
                                            ],
                                            tail: None,
                                        }),
                                    ),
                                    line,
                                },
                                Arm {
                                    pat: Pat::Variant { ty: String::new(), name: "None".to_string(), binds: vec![] },
                                    body: Self::ex(line, ExprKind::Block(Block { stmts: vec![], tail: None })),
                                    line,
                                },
                            ],
                        },
                    )));
                });
                Self::vexpr(line, &res)
            }
            "any" | "all" => {
                let is_all = op == "all";
                let res = self.fresh("res");
                let done_v = self.fresh("done");
                out_stmts.push(Stmt::Var { name: res.clone(), ty: None, value: Self::ex(line, ExprKind::Bool(is_all)), line });
                out_stmts.push(Stmt::Var { name: done_v.clone(), ty: None, value: Self::ex(line, ExprKind::Bool(false)), line });
                let cb = args[0].clone();
                self.emit_pipeline(pipe, Some(&done_v), line, &mut out_stmts, &mut |ctx, vals, sv, stmts| {
                    let cond = ctx.inline_callable(&cb, &vals, &[sv, None], &[None, None], false, line);
                    let test = if is_all { Self::ex(line, ExprKind::Not(Box::new(cond))) } else { cond };
                    stmts.push(Stmt::Expr(Self::ex(
                        line,
                        ExprKind::If {
                            cond: Box::new(test),
                            then: Block {
                                stmts: vec![
                                    Stmt::SetVar { name: res.clone(), value: Self::ex(line, ExprKind::Bool(!is_all)), line },
                                    Stmt::SetVar { name: done_v.clone(), value: Self::ex(line, ExprKind::Bool(true)), line },
                                    Stmt::Break(line),
                                ],
                                tail: None,
                            },
                            els: None,
                        },
                    )));
                });
                Self::vexpr(line, &res)
            }
            "position" => {
                let pos = self.fresh("pos");
                let res = self.fresh("pres");
                let done_v = self.fresh("done");
                out_stmts.push(Stmt::Var { name: pos.clone(), ty: None, value: Self::iexpr(line, 0), line });
                out_stmts.push(Stmt::Var {
                    name: res.clone(),
                    ty: Some(MTy::Option(Box::new(MTy::Int)).to_ast_type()),
                    value: Self::call_expr(line, "None", vec![]),
                    line,
                });
                out_stmts.push(Stmt::Var { name: done_v.clone(), ty: None, value: Self::ex(line, ExprKind::Bool(false)), line });
                let cb = args[0].clone();
                self.emit_pipeline(pipe, Some(&done_v), line, &mut out_stmts, &mut |ctx, vals, sv, stmts| {
                    let cond = ctx.inline_callable(&cb, &vals, &[sv, None], &[None, None], false, line);
                    stmts.push(Stmt::Expr(Self::ex(
                        line,
                        ExprKind::If {
                            cond: Box::new(cond),
                            then: Block {
                                stmts: vec![
                                    Stmt::SetVar { name: res.clone(), value: Self::call_expr(line, "Some", vec![Self::vexpr(line, &pos)]), line },
                                    Stmt::SetVar { name: done_v.clone(), value: Self::ex(line, ExprKind::Bool(true)), line },
                                    Stmt::Break(line),
                                ],
                                tail: None,
                            },
                            els: None,
                        },
                    )));
                    stmts.push(Stmt::SetVar {
                        name: pos.clone(),
                        value: Self::bin(line, BinOp::Add, Self::vexpr(line, &pos), Self::iexpr(line, 1)),
                        line,
                    });
                });
                Self::vexpr(line, &res)
            }
            "partition" => {
                let tv = self.fresh("pt");
                let fv = self.fresh("pf");
                let vty = MTy::Vec(Box::new(elem_ty.clone()));
                let sname = MTy::pair_struct_name(&vty, &vty);
                self.synth_pairs.entry(sname.clone()).or_insert((vty.clone(), vty.clone()));
                out_stmts.push(Stmt::Var {
                    name: tv.clone(),
                    ty: (elem_ty != MTy::Unknown).then(|| vty.to_ast_type()),
                    value: Self::call_expr(line, "vec_new", vec![]),
                    line,
                });
                out_stmts.push(Stmt::Var {
                    name: fv.clone(),
                    ty: (elem_ty != MTy::Unknown).then(|| vty.to_ast_type()),
                    value: Self::call_expr(line, "vec_new", vec![]),
                    line,
                });
                let cb = args[0].clone();
                self.emit_pipeline(pipe, None, line, &mut out_stmts, &mut |ctx, vals, sv, stmts| {
                    let cond = ctx.inline_callable(&cb, &vals, &[sv], &[None], false, line);
                    stmts.push(Stmt::Expr(Self::ex(
                        line,
                        ExprKind::If {
                            cond: Box::new(cond),
                            then: Block {
                                stmts: vec![Stmt::Discard(Self::call_expr(line, "vec_push", vec![Self::vexpr(line, &tv), vals[0].clone()]))],
                                tail: None,
                            },
                            els: Some(Block {
                                stmts: vec![Stmt::Discard(Self::call_expr(line, "vec_push", vec![Self::vexpr(line, &fv), vals[0].clone()]))],
                                tail: None,
                            }),
                        },
                    )));
                });
                Self::ex(
                    line,
                    ExprKind::StructLit {
                        name: sname,
                        fields: vec![("first".to_string(), Self::vexpr(line, &tv)), ("second".to_string(), Self::vexpr(line, &fv))],
                    },
                )
            }
            "to_vec" => {
                let out_ty = match &pair2 {
                    Some((a, b)) => MTy::Pair(Box::new(a.clone()), Box::new(b.clone())),
                    None => elem_ty.clone(),
                };
                let out_v = self.fresh("out");
                let vec_ann = (out_ty != MTy::Unknown).then(|| MTy::Vec(Box::new(out_ty)).to_ast_type());
                out_stmts.push(Stmt::Var { name: out_v.clone(), ty: vec_ann, value: Self::call_expr(line, "vec_new", vec![]), line });
                match hint {
                    SizeHint::Exact(cap_e) => {
                        let cap_v = self.fresh("cap");
                        let wi = self.fresh("wi");
                        out_stmts.push(Stmt::Let { name: cap_v.clone(), ty: None, value: cap_e, line });
                        out_stmts.push(Stmt::Var { name: wi.clone(), ty: None, value: Self::iexpr(line, 0), line });
                        self.emit_pipeline(pipe, None, line, &mut out_stmts, &mut |ctx, vals, _, stmts| {
                            let val_e = val_expr_of(ctx, &vals, stmts);
                            let elv = ctx.fresh("ve");
                            stmts.push(Stmt::Let { name: elv.clone(), ty: None, value: val_e, line });
                            stmts.push(Stmt::Expr(Self::ex(
                                line,
                                ExprKind::If {
                                    cond: Box::new(Self::bin(line, BinOp::Eq, Self::vexpr(line, &wi), Self::iexpr(line, 0))),
                                    then: Block {
                                        stmts: vec![Stmt::SetVar {
                                            name: out_v.clone(),
                                            value: Self::call_expr(line, "vec_fill", vec![Self::vexpr(line, &cap_v), Self::vexpr(line, &elv)]),
                                            line,
                                        }],
                                        tail: None,
                                    },
                                    els: Some(Block {
                                        stmts: vec![Stmt::IndexAssign {
                                            base: out_v.clone(),
                                            vec_path: vec![],
                                            index: Self::vexpr(line, &wi),
                                            path: vec![],
                                            value: Self::vexpr(line, &elv),
                                            line,
                                        }],
                                        tail: None,
                                    }),
                                },
                            )));
                            stmts.push(Stmt::SetVar {
                                name: wi.clone(),
                                value: Self::bin(line, BinOp::Add, Self::vexpr(line, &wi), Self::iexpr(line, 1)),
                                line,
                            });
                        });
                    }
                    _ => {
                        self.emit_pipeline(pipe, None, line, &mut out_stmts, &mut |ctx, vals, _, stmts| {
                            let val_e = val_expr_of(ctx, &vals, stmts);
                            stmts.push(Stmt::Discard(Self::call_expr(line, "vec_push", vec![Self::vexpr(line, &out_v), val_e])));
                        });
                    }
                }
                Self::vexpr(line, &out_v)
            }
            "collect_in" => {
                let arena_e = args[0].clone();
                let out_ty = match &pair2 {
                    Some((a, b)) => MTy::Pair(Box::new(a.clone()), Box::new(b.clone())),
                    None => elem_ty.clone(),
                };
                let out_v = self.fresh("arvec");
                let vec_ann = (out_ty != MTy::Unknown).then(|| MTy::Vec(Box::new(out_ty)).to_ast_type());
                out_stmts.push(Stmt::Var {
                    name: out_v.clone(),
                    ty: vec_ann,
                    value: Self::call_expr(line, "__arvec_new_in", vec![arena_e.clone()]),
                    line,
                });
                match hint {
                    SizeHint::Exact(cap_e) => {
                        let cap_v = self.fresh("ac");
                        let wi = self.fresh("awi");
                        out_stmts.push(Stmt::Let { name: cap_v.clone(), ty: None, value: cap_e, line });
                        out_stmts.push(Stmt::Var { name: wi.clone(), ty: None, value: Self::iexpr(line, 0), line });
                        self.emit_pipeline(pipe, None, line, &mut out_stmts, &mut |ctx, vals, _, stmts| {
                            let val_e = val_expr_of(ctx, &vals, stmts);
                            let elv = ctx.fresh("ae");
                            stmts.push(Stmt::Let { name: elv.clone(), ty: None, value: val_e, line });
                            stmts.push(Stmt::Expr(Self::ex(
                                line,
                                ExprKind::If {
                                    cond: Box::new(Self::bin(line, BinOp::Eq, Self::vexpr(line, &wi), Self::iexpr(line, 0))),
                                    then: Block {
                                        stmts: vec![Stmt::SetVar {
                                            name: out_v.clone(),
                                            value: Self::call_expr(line, "__arvec_fill_in", vec![arena_e.clone(), Self::vexpr(line, &cap_v), Self::vexpr(line, &elv)]),
                                            line,
                                        }],
                                        tail: None,
                                    },
                                    els: Some(Block {
                                        stmts: vec![Stmt::IndexAssign {
                                            base: out_v.clone(),
                                            vec_path: vec![],
                                            index: Self::vexpr(line, &wi),
                                            path: vec![],
                                            value: Self::vexpr(line, &elv),
                                            line,
                                        }],
                                        tail: None,
                                    }),
                                },
                            )));
                            stmts.push(Stmt::SetVar {
                                name: wi.clone(),
                                value: Self::bin(line, BinOp::Add, Self::vexpr(line, &wi), Self::iexpr(line, 1)),
                                line,
                            });
                        });
                    }
                    _ => {
                        self.emit_pipeline(pipe, None, line, &mut out_stmts, &mut |ctx, vals, _, stmts| {
                            let val_e = val_expr_of(ctx, &vals, stmts);
                            stmts.push(Stmt::Discard(Self::call_expr(line, "__arvec_push_in", vec![arena_e.clone(), Self::vexpr(line, &out_v), val_e])));
                        });
                    }
                }
                Self::vexpr(line, &out_v)
            }
            "sort_by" | "sort_by_key" => {
                let is_by_key = op == "sort_by_key";
                let cb = args[0].clone();
                if !is_by_key {
                    self.need_ordering = true;
                }
                let arr = self.fresh("sarr");
                out_stmts.push(Stmt::Var {
                    name: arr.clone(),
                    ty: (elem_ty != MTy::Unknown).then(|| MTy::Vec(Box::new(elem_ty.clone())).to_ast_type()),
                    value: Self::call_expr(line, "vec_new", vec![]),
                    line,
                });
                let keys_v = if is_by_key { Some(self.fresh("skeys")) } else { None };
                let k_ty = if is_by_key {
                    infer_cb_ret_in(self.cat, &self.vars, &cb, &[elem_ty.clone()])
                } else {
                    MTy::Unknown
                };
                if let Some(kv) = &keys_v {
                    out_stmts.push(Stmt::Var {
                        name: kv.clone(),
                        ty: (k_ty != MTy::Unknown).then(|| MTy::Vec(Box::new(k_ty.clone())).to_ast_type()),
                        value: Self::call_expr(line, "vec_new", vec![]),
                        line,
                    });
                }
                match hint {
                    SizeHint::Exact(cap_e) => {
                        let cap_v = self.fresh("scap");
                        let wi = self.fresh("swi");
                        out_stmts.push(Stmt::Let { name: cap_v.clone(), ty: None, value: cap_e, line });
                        out_stmts.push(Stmt::Var { name: wi.clone(), ty: None, value: Self::iexpr(line, 0), line });
                        self.emit_pipeline(pipe, None, line, &mut out_stmts, &mut |ctx, vals, _, stmts| {
                            let elv = ctx.fresh("se");
                            stmts.push(Stmt::Let { name: elv.clone(), ty: None, value: vals[0].clone(), line });
                            let k_expr = if is_by_key {
                                Some(ctx.inline_callable(&cb, &[Self::vexpr(line, &elv)], &[None], &[None], false, line))
                            } else {
                                None
                            };
                            let mut init_s = vec![Stmt::SetVar {
                                name: arr.clone(),
                                value: Self::call_expr(line, "vec_fill", vec![Self::vexpr(line, &cap_v), Self::vexpr(line, &elv)]),
                                line,
                            }];
                            let mut set_s = vec![Stmt::IndexAssign {
                                base: arr.clone(),
                                vec_path: vec![],
                                index: Self::vexpr(line, &wi),
                                path: vec![],
                                value: Self::vexpr(line, &elv),
                                line,
                            }];
                            if let (Some(kv), Some(ke)) = (&keys_v, k_expr) {
                                let kev = ctx.fresh("ske");
                                stmts.push(Stmt::Let { name: kev.clone(), ty: None, value: ke, line });
                                init_s.push(Stmt::SetVar {
                                    name: kv.clone(),
                                    value: Self::call_expr(line, "vec_fill", vec![Self::vexpr(line, &cap_v), Self::vexpr(line, &kev)]),
                                    line,
                                });
                                set_s.push(Stmt::IndexAssign {
                                    base: kv.clone(),
                                    vec_path: vec![],
                                    index: Self::vexpr(line, &wi),
                                    path: vec![],
                                    value: Self::vexpr(line, &kev),
                                    line,
                                });
                            }
                            stmts.push(Stmt::Expr(Self::ex(
                                line,
                                ExprKind::If {
                                    cond: Box::new(Self::bin(line, BinOp::Eq, Self::vexpr(line, &wi), Self::iexpr(line, 0))),
                                    then: Block { stmts: init_s, tail: None },
                                    els: Some(Block { stmts: set_s, tail: None }),
                                },
                            )));
                            stmts.push(Stmt::SetVar {
                                name: wi.clone(),
                                value: Self::bin(line, BinOp::Add, Self::vexpr(line, &wi), Self::iexpr(line, 1)),
                                line,
                            });
                        });
                    }
                    _ => {
                        self.emit_pipeline(pipe, None, line, &mut out_stmts, &mut |ctx, vals, _, stmts| {
                            let elv = ctx.fresh("se");
                            stmts.push(Stmt::Let { name: elv.clone(), ty: None, value: vals[0].clone(), line });
                            stmts.push(Stmt::Discard(Self::call_expr(line, "vec_push", vec![Self::vexpr(line, &arr), Self::vexpr(line, &elv)])));
                            if let Some(kv) = &keys_v {
                                let ke = ctx.inline_callable(&cb, &[Self::vexpr(line, &elv)], &[None], &[None], false, line);
                                stmts.push(Stmt::Discard(Self::call_expr(line, "vec_push", vec![Self::vexpr(line, kv), ke])));
                            }
                        });
                    }
                }
                // Stable bottom-up O(N log N) mergesort
                let sn = self.fresh("sn");
                out_stmts.push(Stmt::Let { name: sn.clone(), ty: None, value: Self::call_expr(line, "vec_len", vec![Self::vexpr(line, &arr)]), line });
                let tmp = self.fresh("stmp");
                let ktmp = self.fresh("sktmp");
                let w = self.fresh("sw");
                let lo = self.fresh("slo");
                let mid = self.fresh("smid");
                let hi = self.fresh("shi");
                let l = self.fresh("sl");
                let r = self.fresh("sr");
                let k = self.fresh("sk");
                let c = self.fresh("sc");
                let mut sort_stmts = Vec::new();
                sort_stmts.push(Stmt::Var {
                    name: tmp.clone(),
                    ty: None,
                    value: Self::call_expr(line, "vec_fill", vec![Self::vexpr(line, &sn), Self::ex(line, ExprKind::Index { base: Box::new(Self::vexpr(line, &arr)), index: Box::new(Self::iexpr(line, 0)) })]),
                    line,
                });
                if let Some(kv) = &keys_v {
                    sort_stmts.push(Stmt::Var {
                        name: ktmp.clone(),
                        ty: None,
                        value: Self::call_expr(line, "vec_fill", vec![Self::vexpr(line, &sn), Self::ex(line, ExprKind::Index { base: Box::new(Self::vexpr(line, kv)), index: Box::new(Self::iexpr(line, 0)) })]),
                        line,
                    });
                }
                sort_stmts.push(Stmt::Var { name: w.clone(), ty: None, value: Self::iexpr(line, 1), line });
                let min_n = |cand: Expr| {
                    Self::ex(
                        line,
                        ExprKind::If {
                            cond: Box::new(Self::bin(line, BinOp::Lt, cand.clone(), Self::vexpr(line, &sn))),
                            then: Block { stmts: vec![], tail: Some(Box::new(cand)) },
                            els: Some(Block { stmts: vec![], tail: Some(Box::new(Self::vexpr(line, &sn))) }),
                        },
                    )
                };
                // Comparison: `!right_lt_left` keeps left on ties -> strictly stable
                let both_valid_cmp = if let Some(kv) = &keys_v {
                    let kr = Self::ex(line, ExprKind::Index { base: Box::new(Self::vexpr(line, kv)), index: Box::new(Self::vexpr(line, &r)) });
                    let kl = Self::ex(line, ExprKind::Index { base: Box::new(Self::vexpr(line, kv)), index: Box::new(Self::vexpr(line, &l)) });
                    Self::ex(line, ExprKind::Not(Box::new(self.emit_lt_expr(&k_ty, kr, kl, line))))
                } else {
                    let al = Self::ex(line, ExprKind::Index { base: Box::new(Self::vexpr(line, &arr)), index: Box::new(Self::vexpr(line, &l)) });
                    let ar = Self::ex(line, ExprKind::Index { base: Box::new(Self::vexpr(line, &arr)), index: Box::new(Self::vexpr(line, &r)) });
                    let ord_res = self.inline_callable(&cb, &[al, ar], &[None, None], &[None, None], false, line);
                    Self::ex(
                        line,
                        ExprKind::Match {
                            scrut: Box::new(ord_res),
                            arms: vec![
                                Arm {
                                    pat: Pat::Variant { ty: "Ordering".to_string(), name: "Greater".to_string(), binds: vec![] },
                                    body: Self::ex(line, ExprKind::Bool(false)),
                                    line,
                                },
                                Arm { pat: Pat::Wild, body: Self::ex(line, ExprKind::Bool(true)), line },
                            ],
                        },
                    )
                };
                let take_left = Self::ex(
                    line,
                    ExprKind::If {
                        cond: Box::new(Self::bin(line, BinOp::Lt, Self::vexpr(line, &l), Self::vexpr(line, &mid))),
                        then: Block {
                            stmts: vec![],
                            tail: Some(Box::new(Self::ex(
                                line,
                                ExprKind::If {
                                    cond: Box::new(Self::bin(line, BinOp::Lt, Self::vexpr(line, &r), Self::vexpr(line, &hi))),
                                    then: Block { stmts: vec![], tail: Some(Box::new(both_valid_cmp)) },
                                    els: Some(Block { stmts: vec![], tail: Some(Box::new(Self::ex(line, ExprKind::Bool(true)))) }),
                                },
                            ))),
                        },
                        els: Some(Block { stmts: vec![], tail: Some(Box::new(Self::ex(line, ExprKind::Bool(false)))) }),
                    },
                );
                let mut then_pick = vec![
                    Stmt::IndexAssign {
                        base: tmp.clone(),
                        vec_path: vec![],
                        index: Self::vexpr(line, &k),
                        path: vec![],
                        value: Self::ex(line, ExprKind::Index { base: Box::new(Self::vexpr(line, &arr)), index: Box::new(Self::vexpr(line, &l)) }),
                        line,
                    },
                ];
                let mut else_pick = vec![
                    Stmt::IndexAssign {
                        base: tmp.clone(),
                        vec_path: vec![],
                        index: Self::vexpr(line, &k),
                        path: vec![],
                        value: Self::ex(line, ExprKind::Index { base: Box::new(Self::vexpr(line, &arr)), index: Box::new(Self::vexpr(line, &r)) }),
                        line,
                    },
                ];
                if let Some(kv) = &keys_v {
                    then_pick.push(Stmt::IndexAssign {
                        base: ktmp.clone(),
                        vec_path: vec![],
                        index: Self::vexpr(line, &k),
                        path: vec![],
                        value: Self::ex(line, ExprKind::Index { base: Box::new(Self::vexpr(line, kv)), index: Box::new(Self::vexpr(line, &l)) }),
                        line,
                    });
                    else_pick.push(Stmt::IndexAssign {
                        base: ktmp.clone(),
                        vec_path: vec![],
                        index: Self::vexpr(line, &k),
                        path: vec![],
                        value: Self::ex(line, ExprKind::Index { base: Box::new(Self::vexpr(line, kv)), index: Box::new(Self::vexpr(line, &r)) }),
                        line,
                    });
                }
                then_pick.push(Stmt::SetVar { name: l.clone(), value: Self::bin(line, BinOp::Add, Self::vexpr(line, &l), Self::iexpr(line, 1)), line });
                else_pick.push(Stmt::SetVar { name: r.clone(), value: Self::bin(line, BinOp::Add, Self::vexpr(line, &r), Self::iexpr(line, 1)), line });

                let merge_loop = Stmt::While {
                    cond: Self::bin(line, BinOp::Lt, Self::vexpr(line, &k), Self::vexpr(line, &hi)),
                    body: Block {
                        stmts: vec![
                            Stmt::Expr(Self::ex(
                                line,
                                ExprKind::If {
                                    cond: Box::new(take_left),
                                    then: Block { stmts: then_pick, tail: None },
                                    els: Some(Block { stmts: else_pick, tail: None }),
                                },
                            )),
                            Stmt::SetVar { name: k.clone(), value: Self::bin(line, BinOp::Add, Self::vexpr(line, &k), Self::iexpr(line, 1)), line },
                        ],
                        tail: None,
                    },
                    line,
                };
                let mut copy_stmts = vec![
                    Stmt::IndexAssign {
                        base: arr.clone(),
                        vec_path: vec![],
                        index: Self::vexpr(line, &c),
                        path: vec![],
                        value: Self::ex(line, ExprKind::Index { base: Box::new(Self::vexpr(line, &tmp)), index: Box::new(Self::vexpr(line, &c)) }),
                        line,
                    },
                ];
                if let Some(kv) = &keys_v {
                    copy_stmts.push(Stmt::IndexAssign {
                        base: kv.clone(),
                        vec_path: vec![],
                        index: Self::vexpr(line, &c),
                        path: vec![],
                        value: Self::ex(line, ExprKind::Index { base: Box::new(Self::vexpr(line, &ktmp)), index: Box::new(Self::vexpr(line, &c)) }),
                        line,
                    });
                }
                copy_stmts.push(Stmt::SetVar { name: c.clone(), value: Self::bin(line, BinOp::Add, Self::vexpr(line, &c), Self::iexpr(line, 1)), line });
                let copy_loop = Stmt::While {
                    cond: Self::bin(line, BinOp::Lt, Self::vexpr(line, &c), Self::vexpr(line, &hi)),
                    body: Block { stmts: copy_stmts, tail: None },
                    line,
                };
                let inner_lo = Stmt::While {
                    cond: Self::bin(line, BinOp::Lt, Self::vexpr(line, &lo), Self::vexpr(line, &sn)),
                    body: Block {
                        stmts: vec![
                            Stmt::Let { name: mid.clone(), ty: None, value: min_n(Self::bin(line, BinOp::Add, Self::vexpr(line, &lo), Self::vexpr(line, &w))), line },
                            Stmt::Let {
                                name: hi.clone(),
                                ty: None,
                                value: min_n(Self::bin(
                                    line,
                                    BinOp::Add,
                                    Self::vexpr(line, &lo),
                                    Self::bin(line, BinOp::Mul, Self::iexpr(line, 2), Self::vexpr(line, &w)),
                                )),
                                line,
                            },
                            Stmt::Var { name: l.clone(), ty: None, value: Self::vexpr(line, &lo), line },
                            Stmt::Var { name: r.clone(), ty: None, value: Self::vexpr(line, &mid), line },
                            Stmt::Var { name: k.clone(), ty: None, value: Self::vexpr(line, &lo), line },
                            merge_loop,
                            Stmt::Var { name: c.clone(), ty: None, value: Self::vexpr(line, &lo), line },
                            copy_loop,
                            Stmt::SetVar {
                                name: lo.clone(),
                                value: Self::bin(
                                    line,
                                    BinOp::Add,
                                    Self::vexpr(line, &lo),
                                    Self::bin(line, BinOp::Mul, Self::iexpr(line, 2), Self::vexpr(line, &w)),
                                ),
                                line,
                            },
                        ],
                        tail: None,
                    },
                    line,
                };
                sort_stmts.push(Stmt::While {
                    cond: Self::bin(line, BinOp::Lt, Self::vexpr(line, &w), Self::vexpr(line, &sn)),
                    body: Block {
                        stmts: vec![
                            Stmt::Var { name: lo.clone(), ty: None, value: Self::iexpr(line, 0), line },
                            inner_lo,
                            Stmt::SetVar {
                                name: w.clone(),
                                value: Self::bin(line, BinOp::Mul, Self::vexpr(line, &w), Self::iexpr(line, 2)),
                                line,
                            },
                        ],
                        tail: None,
                    },
                    line,
                });
                out_stmts.push(Stmt::Expr(Self::ex(
                    line,
                    ExprKind::If {
                        cond: Box::new(Self::bin(line, BinOp::Gt, Self::vexpr(line, &sn), Self::iexpr(line, 1))),
                        then: Block { stmts: sort_stmts, tail: None },
                        els: None,
                    },
                )));
                Self::vexpr(line, &arr)
            }
            "count_by" => {
                let cb = args[0].clone();
                let k_ty = infer_cb_ret_in(self.cat, &self.vars, &cb, &[elem_ty.clone()]);
                let cap = self.emit_hint_cap(&hint, line, &mut out_stmts);
                let sname = MTy::map_struct_name(&k_ty, &MTy::Int);
                self.synth_maps.entry(sname.clone()).or_insert((k_ty.clone(), MTy::Int));
                let tbl = self.fresh("tbl");
                let inline_st = Self::map_uses_inline_st(&k_ty, &MTy::Int);
                let use_mi = if inline_st { k_ty == MTy::Int } else { Self::is_int_like_key(&k_ty) };
                if use_mi {
                    self.need_st_mi = true;
                } else {
                    self.need_st_hk = true;
                }
                let keys_v = if inline_st { None } else { Some(self.fresh("mkeys")) };
                let vals_v = if inline_st { None } else { Some(self.fresh("mvals")) };
                out_stmts.push(Stmt::Var {
                    name: tbl.clone(),
                    ty: Some(Type { name: "Bytes".to_string(), args: vec![], source: None, region: None }),
                    value: Self::call_expr(line, if use_mi { "__st_mi_new" } else { "__st_hk_new" }, vec![cap]),
                    line,
                });
                if let (Some(kv), Some(vv)) = (&keys_v, &vals_v) {
                    out_stmts.push(Stmt::Var {
                        name: kv.clone(),
                        ty: Some(MTy::Vec(Box::new(k_ty.clone())).to_ast_type()),
                        value: Self::call_expr(line, "vec_new", vec![]),
                        line,
                    });
                    out_stmts.push(Stmt::Var {
                        name: vv.clone(),
                        ty: Some(MTy::Vec(Box::new(MTy::Int)).to_ast_type()),
                        value: Self::call_expr(line, "vec_new", vec![]),
                        line,
                    });
                }
                self.emit_pipeline(pipe, None, line, &mut out_stmts, &mut |ctx, vals, sv, stmts| {
                    let k_raw = ctx.inline_callable(&cb, &vals, &[sv], &[None], false, line);
                    let k_var = ctx.fresh("ck");
                    stmts.push(Stmt::Let { name: k_var.clone(), ty: None, value: k_raw, line });
                    let st_k = if use_mi {
                        ctx.key_to_int_expr(&k_ty, Self::vexpr(line, &k_var), line)
                    } else {
                        ctx.key_encode_bytes(&k_ty, Self::vexpr(line, &k_var), line, stmts)
                    };
                    let skv = ctx.fresh("stk");
                    stmts.push(Stmt::Let { name: skv.clone(), ty: None, value: st_k, line });
                    let (find_fn, full_fn, grown_fn, ins_fn, inc_fn) = if use_mi {
                        ("__st_mi_find", "__st_mi_full", "__st_mi_grown", "__st_mi_insert", "__st_mi_inc_at")
                    } else {
                        ("__st_hk_find", "__st_hk_full", "__st_hk_grown", "__st_hk_insert", "__st_hk_inc_at")
                    };
                    let e_var = ctx.fresh("ce");
                    stmts.push(Stmt::Let {
                        name: e_var.clone(),
                        ty: None,
                        value: Self::call_expr(line, find_fn, vec![Self::vexpr(line, &tbl), Self::vexpr(line, &skv)]),
                        line,
                    });
                    let mut miss_stmts = vec![Stmt::Expr(Self::ex(
                        line,
                        ExprKind::If {
                            cond: Box::new(Self::call_expr(line, full_fn, vec![Self::vexpr(line, &tbl)])),
                            then: Block {
                                stmts: vec![Stmt::SetVar {
                                    name: tbl.clone(),
                                    value: Self::call_expr(line, grown_fn, vec![Self::vexpr(line, &tbl)]),
                                    line,
                                }],
                                tail: None,
                            },
                            els: None,
                        },
                    ))];
                    let mut hit_stmts = Vec::new();
                    if let (Some(kv), Some(vv)) = (&keys_v, &vals_v) {
                        let ni = ctx.fresh("ni");
                        miss_stmts.push(Stmt::Let { name: ni.clone(), ty: None, value: Self::call_expr(line, "vec_len", vec![Self::vexpr(line, vv)]), line });
                        miss_stmts.push(Stmt::Discard(Self::call_expr(line, ins_fn, vec![Self::vexpr(line, &tbl), Self::vexpr(line, &skv), Self::vexpr(line, &ni)])));
                        miss_stmts.push(Stmt::Discard(Self::call_expr(line, "vec_push", vec![Self::vexpr(line, kv), Self::vexpr(line, &k_var)])));
                        miss_stmts.push(Stmt::Discard(Self::call_expr(line, "vec_push", vec![Self::vexpr(line, vv), Self::iexpr(line, 1)])));
                        let cur_v = Self::ex(line, ExprKind::Index { base: Box::new(Self::vexpr(line, vv)), index: Box::new(Self::vexpr(line, &e_var)) });
                        hit_stmts.push(Stmt::IndexAssign {
                            base: vv.clone(),
                            vec_path: vec![],
                            index: Self::vexpr(line, &e_var),
                            path: vec![],
                            value: Self::bin(line, BinOp::Add, cur_v, Self::iexpr(line, 1)),
                            line,
                        });
                    } else {
                        miss_stmts.push(Stmt::Discard(Self::call_expr(line, ins_fn, vec![Self::vexpr(line, &tbl), Self::vexpr(line, &skv), Self::iexpr(line, 1)])));
                        hit_stmts.push(Stmt::Discard(Self::call_expr(line, inc_fn, vec![Self::vexpr(line, &tbl), Self::vexpr(line, &e_var)])));
                    }
                    stmts.push(Stmt::Expr(Self::ex(
                        line,
                        ExprKind::If {
                            cond: Box::new(Self::bin(line, BinOp::Lt, Self::vexpr(line, &e_var), Self::iexpr(line, 0))),
                            then: Block { stmts: miss_stmts, tail: None },
                            els: Some(Block { stmts: hit_stmts, tail: None }),
                        },
                    )));
                });
                let mut fields = vec![("tbl".to_string(), Self::vexpr(line, &tbl))];
                if let (Some(kv), Some(vv)) = (keys_v, vals_v) {
                    fields.push(("keys".to_string(), Self::vexpr(line, &kv)));
                    fields.push(("vals".to_string(), Self::vexpr(line, &vv)));
                }
                Self::ex(line, ExprKind::StructLit { name: sname, fields })
            }
            "index_by" | "to_map" => {
                let is_index_by = op == "index_by";
                let (k_ty, v_ty) = if is_index_by {
                    let k = infer_cb_ret_in(self.cat, &self.vars, &args[0], &[elem_ty.clone()]);
                    (k, elem_ty.clone())
                } else if args.is_empty() {
                    match &pair2 {
                        Some((a, b)) => (a.clone(), b.clone()),
                        None => match &elem_ty {
                            MTy::Pair(a, b) => ((**a).clone(), (**b).clone()),
                            _ => (MTy::Unknown, MTy::Unknown),
                        },
                    }
                } else {
                    match infer_cb_ret_in(self.cat, &self.vars, &args[0], &[elem_ty.clone()]) {
                        MTy::Pair(a, b) => (*a, *b),
                        _ => (MTy::Unknown, MTy::Unknown),
                    }
                };
                let cap = self.emit_hint_cap(&hint, line, &mut out_stmts);
                let sname = MTy::map_struct_name(&k_ty, &v_ty);
                self.synth_maps.entry(sname.clone()).or_insert((k_ty.clone(), v_ty.clone()));
                let tbl = self.fresh("tbl");
                let inline_st = Self::map_uses_inline_st(&k_ty, &v_ty);
                let use_mi = if inline_st { k_ty == MTy::Int } else { Self::is_int_like_key(&k_ty) };
                if use_mi {
                    self.need_st_mi = true;
                } else {
                    self.need_st_hk = true;
                }
                let keys_v = if inline_st { None } else { Some(self.fresh("mkeys")) };
                let vals_v = if inline_st { None } else { Some(self.fresh("mvals")) };
                out_stmts.push(Stmt::Var {
                    name: tbl.clone(),
                    ty: Some(Type { name: "Bytes".to_string(), args: vec![], source: None, region: None }),
                    value: Self::call_expr(line, if use_mi { "__st_mi_new" } else { "__st_hk_new" }, vec![cap]),
                    line,
                });
                if let (Some(kv), Some(vv)) = (&keys_v, &vals_v) {
                    out_stmts.push(Stmt::Var {
                        name: kv.clone(),
                        ty: Some(MTy::Vec(Box::new(k_ty.clone())).to_ast_type()),
                        value: Self::call_expr(line, "vec_new", vec![]),
                        line,
                    });
                    out_stmts.push(Stmt::Var {
                        name: vv.clone(),
                        ty: Some(MTy::Vec(Box::new(v_ty.clone())).to_ast_type()),
                        value: Self::call_expr(line, "vec_new", vec![]),
                        line,
                    });
                }
                let cb_opt = args.first().cloned();
                self.emit_pipeline(pipe, None, line, &mut out_stmts, &mut |ctx, vals, sv, stmts| {
                    let (ke, ve) = if is_index_by {
                        let elv = ctx.fresh("ibe");
                        stmts.push(Stmt::Let { name: elv.clone(), ty: None, value: vals[0].clone(), line });
                        let k = ctx.inline_callable(cb_opt.as_ref().unwrap(), &[Self::vexpr(line, &elv)], &[sv], &[None], false, line);
                        (k, Self::vexpr(line, &elv))
                    } else if let Some(cb) = &cb_opt {
                        let pr = ctx.inline_callable(cb, &vals, &[sv], &[None], false, line);
                        let prv = ctx.fresh("tmpr");
                        stmts.push(Stmt::Let { name: prv.clone(), ty: None, value: pr, line });
                        (
                            Self::ex(line, ExprKind::Field { base: Box::new(Self::vexpr(line, &prv)), name: "first".to_string() }),
                            Self::ex(line, ExprKind::Field { base: Box::new(Self::vexpr(line, &prv)), name: "second".to_string() }),
                        )
                    } else if vals.len() == 2 {
                        (vals[0].clone(), vals[1].clone())
                    } else {
                        let prv = ctx.fresh("tmpr");
                        stmts.push(Stmt::Let { name: prv.clone(), ty: None, value: vals[0].clone(), line });
                        (
                            Self::ex(line, ExprKind::Field { base: Box::new(Self::vexpr(line, &prv)), name: "first".to_string() }),
                            Self::ex(line, ExprKind::Field { base: Box::new(Self::vexpr(line, &prv)), name: "second".to_string() }),
                        )
                    };
                    let k_var = ctx.fresh("mk");
                    let v_var = ctx.fresh("mv");
                    stmts.push(Stmt::Let { name: k_var.clone(), ty: None, value: ke, line });
                    stmts.push(Stmt::Let { name: v_var.clone(), ty: None, value: ve, line });
                    let st_k = if use_mi {
                        ctx.key_to_int_expr(&k_ty, Self::vexpr(line, &k_var), line)
                    } else {
                        ctx.key_encode_bytes(&k_ty, Self::vexpr(line, &k_var), line, stmts)
                    };
                    let skv = ctx.fresh("stk");
                    stmts.push(Stmt::Let { name: skv.clone(), ty: None, value: st_k, line });
                    let (find_fn, full_fn, grown_fn, ins_fn, set_fn) = if use_mi {
                        ("__st_mi_find", "__st_mi_full", "__st_mi_grown", "__st_mi_insert", "__st_mi_set_at")
                    } else {
                        ("__st_hk_find", "__st_hk_full", "__st_hk_grown", "__st_hk_insert", "__st_hk_set_at")
                    };
                    let e_var = ctx.fresh("me");
                    stmts.push(Stmt::Let {
                        name: e_var.clone(),
                        ty: None,
                        value: Self::call_expr(line, find_fn, vec![Self::vexpr(line, &tbl), Self::vexpr(line, &skv)]),
                        line,
                    });
                    let mut miss_stmts = vec![Stmt::Expr(Self::ex(
                        line,
                        ExprKind::If {
                            cond: Box::new(Self::call_expr(line, full_fn, vec![Self::vexpr(line, &tbl)])),
                            then: Block {
                                stmts: vec![Stmt::SetVar {
                                    name: tbl.clone(),
                                    value: Self::call_expr(line, grown_fn, vec![Self::vexpr(line, &tbl)]),
                                    line,
                                }],
                                tail: None,
                            },
                            els: None,
                        },
                    ))];
                    let mut hit_stmts = Vec::new();
                    if let (Some(kv), Some(vv)) = (&keys_v, &vals_v) {
                        let ni = ctx.fresh("ni");
                        miss_stmts.push(Stmt::Let { name: ni.clone(), ty: None, value: Self::call_expr(line, "vec_len", vec![Self::vexpr(line, vv)]), line });
                        miss_stmts.push(Stmt::Discard(Self::call_expr(line, ins_fn, vec![Self::vexpr(line, &tbl), Self::vexpr(line, &skv), Self::vexpr(line, &ni)])));
                        miss_stmts.push(Stmt::Discard(Self::call_expr(line, "vec_push", vec![Self::vexpr(line, kv), Self::vexpr(line, &k_var)])));
                        miss_stmts.push(Stmt::Discard(Self::call_expr(line, "vec_push", vec![Self::vexpr(line, vv), Self::vexpr(line, &v_var)])));
                        hit_stmts.push(Stmt::IndexAssign {
                            base: vv.clone(),
                            vec_path: vec![],
                            index: Self::vexpr(line, &e_var),
                            path: vec![],
                            value: Self::vexpr(line, &v_var),
                            line,
                        });
                    } else {
                        miss_stmts.push(Stmt::Discard(Self::call_expr(line, ins_fn, vec![Self::vexpr(line, &tbl), Self::vexpr(line, &skv), Self::vexpr(line, &v_var)])));
                        hit_stmts.push(Stmt::Discard(Self::call_expr(line, set_fn, vec![Self::vexpr(line, &tbl), Self::vexpr(line, &e_var), Self::vexpr(line, &v_var)])));
                    }
                    stmts.push(Stmt::Expr(Self::ex(
                        line,
                        ExprKind::If {
                            cond: Box::new(Self::bin(line, BinOp::Lt, Self::vexpr(line, &e_var), Self::iexpr(line, 0))),
                            then: Block { stmts: miss_stmts, tail: None },
                            els: Some(Block { stmts: hit_stmts, tail: None }),
                        },
                    )));
                });
                let mut fields = vec![("tbl".to_string(), Self::vexpr(line, &tbl))];
                if let (Some(kv), Some(vv)) = (keys_v, vals_v) {
                    fields.push(("keys".to_string(), Self::vexpr(line, &kv)));
                    fields.push(("vals".to_string(), Self::vexpr(line, &vv)));
                }
                Self::ex(line, ExprKind::StructLit { name: sname, fields })
            }
            "group_by" => {
                let cb = args[0].clone();
                let k_ty = infer_cb_ret_in(self.cat, &self.vars, &cb, &[elem_ty.clone()]);
                let cap = self.emit_hint_cap(&hint, line, &mut out_stmts);
                let sname = MTy::map_struct_name(&k_ty, &MTy::Vec(Box::new(elem_ty.clone())));
                self.synth_mapvecs.entry(sname.clone()).or_insert((k_ty.clone(), elem_ty.clone()));
                let use_mi = Self::is_int_like_key(&k_ty);
                if use_mi {
                    self.need_st_mi = true;
                } else {
                    self.need_st_hk = true;
                }
                let tbl = self.fresh("gtbl");
                let keys = self.fresh("gkeys");
                let heads = self.fresh("gheads");
                let tails = self.fresh("gtails");
                let next_idx = self.fresh("gnext");
                let items = self.fresh("gitems");
                out_stmts.push(Stmt::Var {
                    name: tbl.clone(),
                    ty: Some(Type { name: "Bytes".to_string(), args: vec![], source: None, region: None }),
                    value: Self::call_expr(line, if use_mi { "__st_mi_new" } else { "__st_hk_new" }, vec![cap]),
                    line,
                });
                out_stmts.push(Stmt::Var { name: keys.clone(), ty: Some(MTy::Vec(Box::new(k_ty.clone())).to_ast_type()), value: Self::call_expr(line, "vec_new", vec![]), line });
                out_stmts.push(Stmt::Var { name: heads.clone(), ty: Some(MTy::Vec(Box::new(MTy::Int)).to_ast_type()), value: Self::call_expr(line, "vec_new", vec![]), line });
                out_stmts.push(Stmt::Var { name: tails.clone(), ty: Some(MTy::Vec(Box::new(MTy::Int)).to_ast_type()), value: Self::call_expr(line, "vec_new", vec![]), line });
                out_stmts.push(Stmt::Var { name: next_idx.clone(), ty: Some(MTy::Vec(Box::new(MTy::Int)).to_ast_type()), value: Self::call_expr(line, "vec_new", vec![]), line });
                out_stmts.push(Stmt::Var { name: items.clone(), ty: Some(MTy::Vec(Box::new(elem_ty.clone())).to_ast_type()), value: Self::call_expr(line, "vec_new", vec![]), line });

                self.emit_pipeline(pipe, None, line, &mut out_stmts, &mut |ctx, vals, _, stmts| {
                    let elv = ctx.fresh("ge");
                    stmts.push(Stmt::Let { name: elv.clone(), ty: None, value: vals[0].clone(), line });
                    let k_raw = ctx.inline_callable(&cb, &[Self::vexpr(line, &elv)], &[None], &[None], false, line);
                    let kvar = ctx.fresh("gk");
                    stmts.push(Stmt::Let { name: kvar.clone(), ty: None, value: k_raw, line });
                    let idx_v = ctx.fresh("gi");
                    stmts.push(Stmt::Let { name: idx_v.clone(), ty: None, value: Self::call_expr(line, "vec_len", vec![Self::vexpr(line, &items)]), line });
                    stmts.push(Stmt::Discard(Self::call_expr(line, "vec_push", vec![Self::vexpr(line, &items), Self::vexpr(line, &elv)])));
                    stmts.push(Stmt::Discard(Self::call_expr(line, "vec_push", vec![Self::vexpr(line, &next_idx), Self::iexpr(line, -1)])));
                    let st_k = if use_mi {
                        ctx.key_to_int_expr(&k_ty, Self::vexpr(line, &kvar), line)
                    } else {
                        ctx.key_encode_bytes(&k_ty, Self::vexpr(line, &kvar), line, stmts)
                    };
                    let skv = ctx.fresh("gsk");
                    stmts.push(Stmt::Let { name: skv.clone(), ty: None, value: st_k, line });
                    let (find_fn, full_fn, grown_fn, ins_fn) = if use_mi {
                        ("__st_mi_find", "__st_mi_full", "__st_mi_grown", "__st_mi_insert")
                    } else {
                        ("__st_hk_find", "__st_hk_full", "__st_hk_grown", "__st_hk_insert")
                    };
                    let gid = ctx.fresh("gid");
                    stmts.push(Stmt::Let { name: gid.clone(), ty: None, value: Self::call_expr(line, find_fn, vec![Self::vexpr(line, &tbl), Self::vexpr(line, &skv)]), line });
                    let ngid = ctx.fresh("ngid");
                    let miss = Block {
                        stmts: vec![
                            Stmt::Expr(Self::ex(
                                line,
                                ExprKind::If {
                                    cond: Box::new(Self::call_expr(line, full_fn, vec![Self::vexpr(line, &tbl)])),
                                    then: Block {
                                        stmts: vec![Stmt::SetVar { name: tbl.clone(), value: Self::call_expr(line, grown_fn, vec![Self::vexpr(line, &tbl)]), line }],
                                        tail: None,
                                    },
                                    els: None,
                                },
                            )),
                            Stmt::Let { name: ngid.clone(), ty: None, value: Self::call_expr(line, "vec_len", vec![Self::vexpr(line, &heads)]), line },
                            Stmt::Discard(Self::call_expr(line, ins_fn, vec![Self::vexpr(line, &tbl), Self::vexpr(line, &skv), Self::vexpr(line, &ngid)])),
                            Stmt::Discard(Self::call_expr(line, "vec_push", vec![Self::vexpr(line, &keys), Self::vexpr(line, &kvar)])),
                            Stmt::Discard(Self::call_expr(line, "vec_push", vec![Self::vexpr(line, &heads), Self::vexpr(line, &idx_v)])),
                            Stmt::Discard(Self::call_expr(line, "vec_push", vec![Self::vexpr(line, &tails), Self::vexpr(line, &idx_v)])),
                        ],
                        tail: None,
                    };
                    let tcur = ctx.fresh("gt");
                    let hit = Block {
                        stmts: vec![
                            Stmt::Let { name: tcur.clone(), ty: None, value: Self::ex(line, ExprKind::Index { base: Box::new(Self::vexpr(line, &tails)), index: Box::new(Self::vexpr(line, &gid)) }), line },
                            Stmt::IndexAssign { base: next_idx.clone(), vec_path: vec![], index: Self::vexpr(line, &tcur), path: vec![], value: Self::vexpr(line, &idx_v), line },
                            Stmt::IndexAssign { base: tails.clone(), vec_path: vec![], index: Self::vexpr(line, &gid), path: vec![], value: Self::vexpr(line, &idx_v), line },
                        ],
                        tail: None,
                    };
                    stmts.push(Stmt::Expr(Self::ex(
                        line,
                        ExprKind::If {
                            cond: Box::new(Self::bin(line, BinOp::Lt, Self::vexpr(line, &gid), Self::iexpr(line, 0))),
                            then: miss,
                            els: Some(hit),
                        },
                    )));
                });
                Self::ex(
                    line,
                    ExprKind::StructLit {
                        name: sname,
                        fields: vec![
                            ("tbl".to_string(), Self::vexpr(line, &tbl)),
                            ("keys".to_string(), Self::vexpr(line, &keys)),
                            ("heads".to_string(), Self::vexpr(line, &heads)),
                            ("tails".to_string(), Self::vexpr(line, &tails)),
                            ("next_idx".to_string(), Self::vexpr(line, &next_idx)),
                            ("items".to_string(), Self::vexpr(line, &items)),
                        ],
                    },
                )
            }
            _ => return None,
        };
        self.fused_count += 1;
        Some(Self::ex(line, ExprKind::Block(Block { stmts: out_stmts, tail: Some(Box::new(tail_expr)) })))
    }

    fn resolve_map_ty(&self, recv: &Expr) -> Option<(MTy, MTy)> {
        match self.infer_ty(recv) {
            MTy::Map(k, v) => Some((*k, *v)),
            MTy::Named(sn) => {
                if let Some((k, v)) = self.synth_maps.get(&sn) {
                    Some((k.clone(), v.clone()))
                } else if let Some((k, a)) = self.synth_mapvecs.get(&sn) {
                    Some((k.clone(), MTy::Vec(Box::new(a.clone()))))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn lower_map_method(&mut self, recv: Expr, name: &str, args: Vec<Expr>, line: usize) -> Option<Expr> {
        let Some((k_ty, v_ty)) = self.resolve_map_ty(&recv) else { return None };
        let mut stmts = Vec::new();
        let mv = if let ExprKind::Var(vn) = &recv.kind {
            vn.clone()
        } else {
            let tmp = self.fresh("m");
            stmts.push(Stmt::Let { name: tmp.clone(), ty: None, value: recv, line });
            tmp
        };
        let tbl_e = Self::ex(line, ExprKind::Field { base: Box::new(Self::vexpr(line, &mv)), name: "tbl".to_string() });
        let is_group = matches!(&v_ty, MTy::Vec(_));
        let inline_st = !is_group && Self::map_uses_inline_st(&k_ty, &v_ty);
        if name == "len" && args.is_empty() {
            self.fused_count += 1;
            let len_e = if inline_st {
                self.need_st_mi |= k_ty == MTy::Int;
                self.need_st_hk |= k_ty == MTy::Str;
                Self::call_expr(line, "__st_len", vec![tbl_e])
            } else {
                Self::call_expr(line, "vec_len", vec![Self::ex(line, ExprKind::Field { base: Box::new(Self::vexpr(line, &mv)), name: "keys".to_string() })])
            };
            return Some(if stmts.is_empty() {
                len_e
            } else {
                Self::ex(line, ExprKind::Block(Block { stmts, tail: Some(Box::new(len_e)) }))
            });
        }
        let use_mi = if inline_st { k_ty == MTy::Int } else { Self::is_int_like_key(&k_ty) };
        if use_mi {
            self.need_st_mi = true;
        } else {
            self.need_st_hk = true;
        }
        let st_k = if use_mi {
            self.key_to_int_expr(&k_ty, args[0].clone(), line)
        } else {
            self.key_encode_bytes(&k_ty, args[0].clone(), line, &mut stmts)
        };
        let find_fn = if use_mi { "__st_mi_find" } else { "__st_hk_find" };
        let val_fn = if use_mi { "__st_mi_val_at" } else { "__st_hk_val_at" };
        let e_v = self.fresh("me");
        stmts.push(Stmt::Let { name: e_v.clone(), ty: None, value: Self::call_expr(line, find_fn, vec![tbl_e.clone(), st_k]), line });
        self.fused_count += 1;
        let res = match name {
            "has" => Self::bin(line, BinOp::Ge, Self::vexpr(line, &e_v), Self::iexpr(line, 0)),
            "get" => {
                if let MTy::Vec(a_ty) = &v_ty {
                    let g_out = self.fresh("go");
                    let cur = self.fresh("gc");
                    let heads_e = Self::ex(line, ExprKind::Field { base: Box::new(Self::vexpr(line, &mv)), name: "heads".to_string() });
                    let next_e = Self::ex(line, ExprKind::Field { base: Box::new(Self::vexpr(line, &mv)), name: "next_idx".to_string() });
                    let items_e = Self::ex(line, ExprKind::Field { base: Box::new(Self::vexpr(line, &mv)), name: "items".to_string() });
                    let build = Block {
                        stmts: vec![
                            Stmt::Var {
                                name: g_out.clone(),
                                ty: Some(MTy::Vec(a_ty.clone()).to_ast_type()),
                                value: Self::call_expr(line, "vec_new", vec![]),
                                line,
                            },
                            Stmt::Var {
                                name: cur.clone(),
                                ty: None,
                                value: Self::ex(line, ExprKind::Index { base: Box::new(heads_e), index: Box::new(Self::vexpr(line, &e_v)) }),
                                line,
                            },
                            Stmt::While {
                                cond: Self::bin(line, BinOp::Ge, Self::vexpr(line, &cur), Self::iexpr(line, 0)),
                                body: Block {
                                    stmts: vec![
                                        Stmt::Discard(Self::call_expr(
                                            line,
                                            "vec_push",
                                            vec![
                                                Self::vexpr(line, &g_out),
                                                Self::ex(line, ExprKind::Index { base: Box::new(items_e), index: Box::new(Self::vexpr(line, &cur)) }),
                                            ],
                                        )),
                                        Stmt::SetVar {
                                            name: cur.clone(),
                                            value: Self::ex(line, ExprKind::Index { base: Box::new(next_e), index: Box::new(Self::vexpr(line, &cur)) }),
                                            line,
                                        },
                                    ],
                                    tail: None,
                                },
                                line,
                            },
                        ],
                        tail: Some(Box::new(Self::call_expr(line, "Some", vec![Self::vexpr(line, &g_out)]))),
                    };
                    Self::ex(
                        line,
                        ExprKind::If {
                            cond: Box::new(Self::bin(line, BinOp::Ge, Self::vexpr(line, &e_v), Self::iexpr(line, 0))),
                            then: build,
                            els: Some(Block { stmts: vec![], tail: Some(Box::new(Self::call_expr(line, "None", vec![]))) }),
                        },
                    )
                } else {
                    let val_e = if inline_st {
                        Self::call_expr(line, val_fn, vec![tbl_e, Self::vexpr(line, &e_v)])
                    } else {
                        let vals_e = Self::ex(line, ExprKind::Field { base: Box::new(Self::vexpr(line, &mv)), name: "vals".to_string() });
                        Self::ex(line, ExprKind::Index { base: Box::new(vals_e), index: Box::new(Self::vexpr(line, &e_v)) })
                    };
                    Self::ex(
                        line,
                        ExprKind::If {
                            cond: Box::new(Self::bin(line, BinOp::Ge, Self::vexpr(line, &e_v), Self::iexpr(line, 0))),
                            then: Block { stmts: vec![], tail: Some(Box::new(Self::call_expr(line, "Some", vec![val_e]))) },
                            els: Some(Block { stmts: vec![], tail: Some(Box::new(Self::call_expr(line, "None", vec![]))) }),
                        },
                    )
                }
            }
            "get_or" => {
                let val_e = if inline_st {
                    Self::call_expr(line, val_fn, vec![tbl_e, Self::vexpr(line, &e_v)])
                } else {
                    let vals_e = Self::ex(line, ExprKind::Field { base: Box::new(Self::vexpr(line, &mv)), name: "vals".to_string() });
                    Self::ex(line, ExprKind::Index { base: Box::new(vals_e), index: Box::new(Self::vexpr(line, &e_v)) })
                };
                Self::ex(
                    line,
                    ExprKind::If {
                        cond: Box::new(Self::bin(line, BinOp::Ge, Self::vexpr(line, &e_v), Self::iexpr(line, 0))),
                        then: Block { stmts: vec![], tail: Some(Box::new(val_e)) },
                        els: Some(Block { stmts: vec![], tail: Some(Box::new(args[1].clone())) }),
                    },
                )
            }
            _ => return None,
        };
        Some(Self::ex(line, ExprKind::Block(Block { stmts, tail: Some(Box::new(res)) })))
    }

    fn lower_block(&mut self, b: &mut Block) {
        let mark = self.vars.len();
        let stmts = std::mem::take(&mut b.stmts);
        let mut out = Vec::with_capacity(stmts.len());
        let mut i = 0usize;
        while i < stmts.len() {
            if let Stmt::Let { name, value, line, .. } = &stmts[i] {
                if name.starts_with("__for_src#") {
                    if let Some(Stmt::While { cond, body: wbody, .. }) = stmts.get(i + 1) {
                        if let ExprKind::Call { name: cn, .. } = &cond.kind {
                            if cn.starts_with("__for_cond#") {
                                if let Some(mut pipe) = self.extract_pipeline(value) {
                                    let _ = &mut pipe;
                                    let mut idx_var: Option<String> = None;
                                    let mut elem_var: Option<String> = None;
                                    let mut rest_stmts = Vec::new();
                                    for ws in &wbody.stmts {
                                        if idx_var.is_none() {
                                            if let Stmt::Let { name: ln, value: lv, .. } = ws {
                                                if matches!(&lv.kind, ExprKind::Call { name: fnm, .. } if fnm.starts_with("__for_idx#")) {
                                                    idx_var = Some(ln.clone());
                                                    continue;
                                                }
                                            }
                                        }
                                        if elem_var.is_none() {
                                            if let Stmt::Let { name: ln, value: lv, .. } = ws {
                                                if matches!(&lv.kind, ExprKind::Call { name: fnm, .. } if fnm.starts_with("__for_elem#")) {
                                                    elem_var = Some(ln.clone());
                                                    continue;
                                                }
                                            }
                                        }
                                        rest_stmts.push(ws.clone());
                                    }
                                    let el_ty = pipe.elem_ty();
                                    let p2 = pipe.pair2();
                                    let inner_mark = self.vars.len();
                                    if let Some(iv) = &idx_var {
                                        let ity = match &p2 {
                                            Some((a, _)) => a.clone(),
                                            None => match &el_ty {
                                                MTy::Pair(a, _) => (**a).clone(),
                                                _ => MTy::Int,
                                            },
                                        };
                                        self.vars.push((iv.clone(), ity));
                                    }
                                    if let Some(ev) = &elem_var {
                                        let ety = match &p2 {
                                            Some((_, b)) => b.clone(),
                                            None => match (&idx_var, &el_ty) {
                                                (Some(_), MTy::Pair(_, b)) => (**b).clone(),
                                                _ => el_ty.clone(),
                                            },
                                        };
                                        self.vars.push((ev.clone(), ety));
                                    }
                                    let mut user_body = Block { stmts: rest_stmts, tail: wbody.tail.clone() };
                                    self.lower_block(&mut user_body);
                                    self.vars.truncate(inner_mark);

                                    let fline = *line;
                                    let has_break = expr_contains_break(&user_body);
                                    let is_multi_loop = matches!(&pipe, Pipeline::Chain { .. } | Pipeline::Zip { .. });
                                    let done_var = (has_break && is_multi_loop).then(|| self.fresh("fdone"));
                                    if let Some(dv) = &done_var {
                                        out.push(Stmt::Var { name: dv.clone(), ty: None, value: Self::ex(fline, ExprKind::Bool(false)), line: fline });
                                        rewrite_break_set_done(&mut user_body, dv);
                                    }
                                    let idx_counter = if idx_var.is_some() && p2.is_none() && !matches!(el_ty, MTy::Pair(..)) {
                                        let ic = self.fresh("fi");
                                        out.push(Stmt::Var { name: ic.clone(), ty: None, value: Self::iexpr(fline, 0), line: fline });
                                        Some(ic)
                                    } else {
                                        None
                                    };
                                    self.emit_pipeline(pipe, done_var.as_deref(), fline, &mut out, &mut |ctx, vals, sv, stmts| {
                                        let mut ub = user_body.clone();
                                        if let Some(sv_val) = sv {
                                            if let Some(ev) = &elem_var {
                                                let mut sv_map = HashMap::new();
                                                sv_map.insert(ev.clone(), sv_val);
                                                let mut ren = HashMap::new();
                                                let pm = HashMap::new();
                                                ctx.alpha_rename_block(&mut ub, &pm, &mut ren, &sv_map);
                                            }
                                            if let Some(iv) = &idx_var {
                                                if let Some(ic) = &idx_counter {
                                                    stmts.push(Stmt::Let { name: iv.clone(), ty: None, value: Self::vexpr(fline, ic), line: fline });
                                                    stmts.push(Stmt::SetVar { name: ic.clone(), value: Self::bin(fline, BinOp::Add, Self::vexpr(fline, ic), Self::iexpr(fline, 1)), line: fline });
                                                }
                                            }
                                        } else if let Some(iv) = &idx_var {
                                            if vals.len() == 2 {
                                                stmts.push(Stmt::Let { name: iv.clone(), ty: None, value: vals[0].clone(), line: fline });
                                                if let Some(ev) = &elem_var {
                                                    stmts.push(Stmt::Let { name: ev.clone(), ty: None, value: vals[1].clone(), line: fline });
                                                }
                                            } else if matches!(el_ty, MTy::Pair(..)) {
                                                let pv = ctx.fresh("fp");
                                                stmts.push(Stmt::Let { name: pv.clone(), ty: None, value: vals[0].clone(), line: fline });
                                                stmts.push(Stmt::Let {
                                                    name: iv.clone(),
                                                    ty: None,
                                                    value: Self::ex(fline, ExprKind::Field { base: Box::new(Self::vexpr(fline, &pv)), name: "first".to_string() }),
                                                    line: fline,
                                                });
                                                if let Some(ev) = &elem_var {
                                                    stmts.push(Stmt::Let {
                                                        name: ev.clone(),
                                                        ty: None,
                                                        value: Self::ex(fline, ExprKind::Field { base: Box::new(Self::vexpr(fline, &pv)), name: "second".to_string() }),
                                                        line: fline,
                                                    });
                                                }
                                            } else if let Some(ic) = &idx_counter {
                                                stmts.push(Stmt::Let { name: iv.clone(), ty: None, value: Self::vexpr(fline, ic), line: fline });
                                                stmts.push(Stmt::SetVar { name: ic.clone(), value: Self::bin(fline, BinOp::Add, Self::vexpr(fline, ic), Self::iexpr(fline, 1)), line: fline });
                                                if let Some(ev) = &elem_var {
                                                    stmts.push(Stmt::Let { name: ev.clone(), ty: None, value: vals[0].clone(), line: fline });
                                                }
                                            }
                                        } else if let Some(ev) = &elem_var {
                                            stmts.push(Stmt::Let { name: ev.clone(), ty: None, value: vals[0].clone(), line: fline });
                                        }
                                        stmts.extend(ub.stmts);
                                        if let Some(t) = ub.tail {
                                            stmts.push(Stmt::Expr(*t));
                                        }
                                    });
                                    self.fused_count += 1;
                                    i += 2;
                                    continue;
                                }
                            }
                        }
                    }
                }
            }
            let mut s = stmts[i].clone();
            match &mut s {
                Stmt::Let { name, ty, value, .. } | Stmt::Var { name, ty, value, .. } => {
                    let orig_vt = self.infer_ty(value);
                    let prev_err = self.expected_err.clone();
                    if let Some(MTy::Result(er, _)) = ty.as_ref().map(MTy::from_ast) {
                        if *er != MTy::Unknown {
                            self.expected_err = Some(*er);
                        }
                    }
                    self.lower_expr(value);
                    self.expected_err = prev_err;
                    let mut t = ty.as_ref().map(MTy::from_ast).filter(|t| *t != MTy::Unknown).unwrap_or_else(|| {
                        if orig_vt != MTy::Unknown {
                            orig_vt.clone()
                        } else {
                            self.infer_ty(value)
                        }
                    });
                    if let MTy::Vec(ref inner) = t {
                        if **inner == MTy::Unknown {
                            let vt = if orig_vt != MTy::Unknown { orig_vt } else { self.infer_ty(value) };
                            if vt != MTy::Unknown {
                                t = vt;
                            }
                        }
                    }
                    self.vars.push((name.clone(), t));
                }
                Stmt::SetVar { value, .. } | Stmt::Assign { value, .. } | Stmt::Expr(value) | Stmt::Discard(value) | Stmt::Return(value, _) => {
                    self.lower_expr(value);
                }
                Stmt::IndexAssign { index, value, .. } => {
                    self.lower_expr(index);
                    self.lower_expr(value);
                }
                Stmt::LetFields { ty, fields, value, .. } => {
                    let orig_vt = self.infer_ty(value);
                    self.lower_expr(value);
                    let vt = if orig_vt != MTy::Unknown { orig_vt } else { self.infer_ty(value) };
                    if ty == "Pair" {
                        if let MTy::Pair(a, b) = vt {
                            let sname = MTy::pair_struct_name(&a, &b);
                            self.synth_pairs.entry(sname.clone()).or_insert(((*a).clone(), (*b).clone()));
                            *ty = sname;
                            for f in fields.iter() {
                                self.vars.push((f.clone(), if f == "first" { (*a).clone() } else { (*b).clone() }));
                            }
                            out.push(s);
                            i += 1;
                            continue;
                        }
                    }
                    for f in fields.iter() {
                        let ft = self.cat.structs.get(ty.as_str()).and_then(|fs| fs.iter().find(|(n, _)| n == f).map(|(_, t)| t.clone())).unwrap_or(MTy::Unknown);
                        self.vars.push((f.clone(), ft));
                    }
                }
                Stmt::LetPair { tx, rx, value, .. } => {
                    self.lower_expr(value);
                    self.vars.push((tx.clone(), MTy::Unknown));
                    self.vars.push((rx.clone(), MTy::Unknown));
                }
                Stmt::While { cond, body, .. } => {
                    self.lower_expr(cond);
                    self.lower_block(body);
                }
                Stmt::Break(_) | Stmt::Continue(_) => {}
            }
            out.push(s);
            i += 1;
        }
        b.stmts = out;
        if let Some(t) = &mut b.tail {
            self.lower_expr(t);
        }
        self.vars.truncate(mark);
    }

    fn lower_expr(&mut self, e: &mut Expr) {
        let line = e.line;
        match &mut e.kind {
            ExprKind::Variant { ty, name, .. } if ty == "Ordering" || (ty.is_empty() && matches!(name.as_str(), "Less" | "Equal" | "Greater")) => {
                self.need_ordering = true;
            }
            ExprKind::StructLit { name, fields } => {
                for (_, fe) in fields.iter_mut() {
                    self.lower_expr(fe);
                }
                if name == "Pair" && !self.cat.structs.contains_key("Pair") && fields.len() == 2 {
                    let a_ty = fields.iter().find(|(k, _)| k == "first").map(|(_, e)| self.infer_ty(e)).unwrap_or(MTy::Unknown);
                    let b_ty = fields.iter().find(|(k, _)| k == "second").map(|(_, e)| self.infer_ty(e)).unwrap_or(MTy::Unknown);
                    let sname = MTy::pair_struct_name(&a_ty, &b_ty);
                    self.synth_pairs.entry(sname.clone()).or_insert((a_ty, b_ty));
                    *name = sname;
                    self.fused_count += 1;
                }
            }
            ExprKind::Call { name, args, .. } => {
                for a in args.iter_mut() {
                    self.lower_expr(a);
                }
                if name == "Pair" && args.len() == 2 && !self.cat.structs.contains_key("Pair") {
                    let a_ty = self.infer_ty(&args[0]);
                    let b_ty = self.infer_ty(&args[1]);
                    let sname = MTy::pair_struct_name(&a_ty, &b_ty);
                    self.synth_pairs.entry(sname.clone()).or_insert((a_ty, b_ty));
                    self.fused_count += 1;
                    *e = Self::ex(
                        line,
                        ExprKind::StructLit {
                            name: sname,
                            fields: vec![("first".to_string(), args[0].clone()), ("second".to_string(), args[1].clone())],
                        },
                    );
                }
            }
            ExprKind::Method { recv, name, args, site } => {
                // Convert `std/iter` consumer or `Map` method or `Vec`/`Slice`/`Bytes` `.len()`
                if site.borrow().is_none() {
                    if let Some(res) = self.lower_map_method((**recv).clone(), name, args.clone(), line) {
                        *e = res;
                        self.lower_expr(e);
                        return;
                    }
                    if name == "len" && args.is_empty() {
                        match self.infer_ty(recv) {
                            MTy::Vec(_) | MTy::Slice(_) => {
                                self.lower_expr(recv);
                                self.fused_count += 1;
                                *e = Self::call_expr(line, "vec_len", vec![(**recv).clone()]);
                                return;
                            }
                            MTy::Bytes => {
                                self.lower_expr(recv);
                                self.fused_count += 1;
                                *e = Self::call_expr(line, "bytes_len", vec![(**recv).clone()]);
                                return;
                            }
                            _ => {}
                        }
                    }
                    if Self::is_consumer_name(name, args.len()) {
                        if let Some(pipe) = self.extract_pipeline(recv) {
                            if let Some(mut lowered) = self.lower_consumer(pipe, name, args, line) {
                                self.lower_expr(&mut lowered);
                                *e = lowered;
                                return;
                            }
                        }
                    }
                }
                self.lower_expr(recv);
                for a in args {
                    self.lower_expr(a);
                }
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                self.lower_expr(lhs);
                self.lower_expr(rhs);
            }
            ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _)
            | ExprKind::Decode { arg: x, .. } | ExprKind::Field { base: x, .. } | ExprKind::Is { scrut: x, .. } => {
                self.lower_expr(x);
            }
            ExprKind::Index { base, index } => {
                self.lower_expr(base);
                self.lower_expr(index);
            }
            ExprKind::Spawn { args, .. } | ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } | ExprKind::VecLit(args) => {
                for a in args {
                    self.lower_expr(a);
                }
            }
            ExprKind::NewIn { fields, .. } => {
                for (_, fe) in fields {
                    self.lower_expr(fe);
                }
            }
            ExprKind::If { cond, then, els } => {
                self.lower_expr(cond);
                let prev_err = self.expected_err.clone();
                if let Some(el) = els.as_ref() {
                    let t_then = infer_block_ty_in(self.cat, &self.vars, then);
                    let t_else = infer_block_ty_in(self.cat, &self.vars, el);
                    if let MTy::Result(er, _) = merge_mty(t_then, t_else) {
                        if *er != MTy::Unknown {
                            self.expected_err = Some(*er);
                        }
                    }
                }
                self.lower_block(then);
                if let Some(el) = els {
                    self.lower_block(el);
                }
                self.expected_err = prev_err;
            }
            ExprKind::Match { scrut, arms } => {
                self.lower_expr(scrut);
                let sty = self.infer_ty(scrut);
                let prev_err = self.expected_err.clone();
                for arm in arms.iter() {
                    let mark = self.vars.len();
                    bind_pat_vars_in(self.cat, &mut self.vars, &arm.pat, &sty);
                    if let MTy::Result(er, _) = self.infer_ty(&arm.body) {
                        if *er != MTy::Unknown {
                            self.expected_err = Some(*er);
                            self.vars.truncate(mark);
                            break;
                        }
                    }
                    self.vars.truncate(mark);
                }
                for arm in arms {
                    let mark = self.vars.len();
                    bind_pat_vars_in(self.cat, &mut self.vars, &arm.pat, &sty);
                    self.lower_expr(&mut arm.body);
                    self.vars.truncate(mark);
                }
                self.expected_err = prev_err;
            }
            ExprKind::Select { arms, .. } => {
                for arm in arms {
                    let mark = self.vars.len();
                    match &mut arm.kind {
                        crate::parser::SelectArmKind::Recv { chan, .. }
                        | crate::parser::SelectArmKind::CtxDone { ctx: chan, .. }
                        | crate::parser::SelectArmKind::After(chan) => self.lower_expr(chan),
                        crate::parser::SelectArmKind::Send { chan, val } => {
                            self.lower_expr(chan);
                            self.lower_expr(val);
                        }
                        crate::parser::SelectArmKind::Default => {}
                    }
                    self.lower_expr(&mut arm.body);
                    self.vars.truncate(mark);
                }
            }
            ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => self.lower_block(b),
            ExprKind::With { value, body, .. } => {
                self.lower_expr(value);
                self.lower_block(body);
            }
            _ => {}
        }
    }

    fn is_consumer_name(name: &str, nargs: usize) -> bool {
        match name {
            "count" | "sum" | "product" | "min" | "max" | "to_vec" => nargs == 0,
            "to_map" => nargs <= 1,
            "reduce" | "for_each" | "try_reduce" | "try_for_each" | "min_by_key" | "max_by_key"
            | "find" | "find_map" | "any" | "all" | "position" | "partition" | "group_by"
            | "count_by" | "index_by" | "sort_by" | "sort_by_key" | "collect_in" => nargs == 1,
            "fold" | "try_fold" => nargs == 2,
            "try_fold_ctx" => nargs == 3,
            _ => false,
        }
    }
}

fn rewrite_iter_types_in_type(
    t: &mut Type,
    synth_pairs: &mut BTreeMap<String, (MTy, MTy)>,
    synth_maps: &mut BTreeMap<String, (MTy, MTy)>,
    synth_mapvecs: &mut BTreeMap<String, (MTy, MTy)>,
    changed: &mut bool,
) {
    for a in &mut t.args {
        rewrite_iter_types_in_type(a, synth_pairs, synth_maps, synth_mapvecs, changed);
    }
    if t.name == "Pair" && t.args.len() == 2 {
        let a = MTy::from_ast(&t.args[0]);
        let b = MTy::from_ast(&t.args[1]);
        let sn = MTy::pair_struct_name(&a, &b);
        synth_pairs.entry(sn.clone()).or_insert((a, b));
        t.name = sn;
        t.args.clear();
        *changed = true;
    } else if t.name == "Map" && t.args.len() == 2 {
        let k = MTy::from_ast(&t.args[0]);
        let v = MTy::from_ast(&t.args[1]);
        let sn = MTy::map_struct_name(&k, &v);
        if let MTy::Vec(a) = v {
            synth_mapvecs.entry(sn.clone()).or_insert((k, *a));
        } else {
            synth_maps.entry(sn.clone()).or_insert((k, v));
        }
        t.name = sn;
        t.args.clear();
        *changed = true;
    }
}

fn rewrite_types_in_block(
    b: &mut Block,
    sp: &mut BTreeMap<String, (MTy, MTy)>,
    sm: &mut BTreeMap<String, (MTy, MTy)>,
    smv: &mut BTreeMap<String, (MTy, MTy)>,
    ch: &mut bool,
) {
    for s in &mut b.stmts {
        match s {
            Stmt::Let { ty, value, .. } | Stmt::Var { ty, value, .. } => {
                if let Some(t) = ty {
                    rewrite_iter_types_in_type(t, sp, sm, smv, ch);
                }
                rewrite_types_in_expr(value, sp, sm, smv, ch);
            }
            Stmt::SetVar { value, .. } | Stmt::Assign { value, .. } | Stmt::Expr(value)
            | Stmt::Discard(value) | Stmt::Return(value, _) | Stmt::LetFields { value, .. }
            | Stmt::LetPair { value, .. } => rewrite_types_in_expr(value, sp, sm, smv, ch),
            Stmt::IndexAssign { index, value, .. } => {
                rewrite_types_in_expr(index, sp, sm, smv, ch);
                rewrite_types_in_expr(value, sp, sm, smv, ch);
            }
            Stmt::While { cond, body, .. } => {
                rewrite_types_in_expr(cond, sp, sm, smv, ch);
                rewrite_types_in_block(body, sp, sm, smv, ch);
            }
            Stmt::Break(_) | Stmt::Continue(_) => {}
        }
    }
    if let Some(t) = &mut b.tail {
        rewrite_types_in_expr(t, sp, sm, smv, ch);
    }
}

fn rewrite_types_in_expr(
    e: &mut Expr,
    sp: &mut BTreeMap<String, (MTy, MTy)>,
    sm: &mut BTreeMap<String, (MTy, MTy)>,
    smv: &mut BTreeMap<String, (MTy, MTy)>,
    ch: &mut bool,
) {
    match &mut e.kind {
        ExprKind::Call { args, .. } | ExprKind::Spawn { args, .. } | ExprKind::Variant { args, .. }
        | ExprKind::StaticCall { args, .. } | ExprKind::VecLit(args) => {
            for a in args {
                rewrite_types_in_expr(a, sp, sm, smv, ch);
            }
        }
        ExprKind::Method { recv, args, .. } => {
            rewrite_types_in_expr(recv, sp, sm, smv, ch);
            for a in args {
                rewrite_types_in_expr(a, sp, sm, smv, ch);
            }
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            rewrite_types_in_expr(lhs, sp, sm, smv, ch);
            rewrite_types_in_expr(rhs, sp, sm, smv, ch);
        }
        ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _)
        | ExprKind::Field { base: x, .. } | ExprKind::Is { scrut: x, .. } => rewrite_types_in_expr(x, sp, sm, smv, ch),
        ExprKind::Decode { target, arg } => {
            rewrite_iter_types_in_type(target, sp, sm, smv, ch);
            rewrite_types_in_expr(arg, sp, sm, smv, ch);
        }
        ExprKind::Index { base, index } => {
            rewrite_types_in_expr(base, sp, sm, smv, ch);
            rewrite_types_in_expr(index, sp, sm, smv, ch);
        }
        ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => {
            for (_, fe) in fields {
                rewrite_types_in_expr(fe, sp, sm, smv, ch);
            }
        }
        ExprKind::If { cond, then, els } => {
            rewrite_types_in_expr(cond, sp, sm, smv, ch);
            rewrite_types_in_block(then, sp, sm, smv, ch);
            if let Some(el) = els {
                rewrite_types_in_block(el, sp, sm, smv, ch);
            }
        }
        ExprKind::Match { scrut, arms } => {
            rewrite_types_in_expr(scrut, sp, sm, smv, ch);
            for a in arms {
                rewrite_types_in_expr(&mut a.body, sp, sm, smv, ch);
            }
        }
        ExprKind::Block(b) | ExprKind::TryBlock(b) | ExprKind::Arena { block: b, .. } => {
            rewrite_types_in_block(b, sp, sm, smv, ch);
        }
        ExprKind::With { value, body, .. } => {
            rewrite_types_in_expr(value, sp, sm, smv, ch);
            rewrite_types_in_block(body, sp, sm, smv, ch);
        }
        _ => {}
    }
}

fn fuse_chains(prog: &mut Program) -> usize {
    let mut empty_h = HashMap::new();
    for f in &mut prog.fns {
        inline_tmp_iter_chains_block(&mut f.body, &mut empty_h);
    }
    for t in &mut prog.tests {
        inline_tmp_iter_chains_block(&mut t.body, &mut empty_h);
    }

    let cat = MonoCatalog::from_prog(prog);
    let mut synth_pairs = BTreeMap::new();
    let mut synth_maps = BTreeMap::new();
    let mut synth_mapvecs = BTreeMap::new();
    let mut total_fused = 0usize;
    let mut need_ordering = false;
    let mut need_str_lt = false;
    let mut need_st_mi = false;
    let mut need_st_hk = false;
    let mut next_id = 0usize;

    for f in &mut prog.fns {
        let vars: Vec<(String, MTy)> = f.params.iter().map(|p| (p.name.clone(), MTy::from_ast(&p.ty))).collect();
        let expected_err = f
            .ret
            .as_ref()
            .map(MTy::from_ast)
            .and_then(|t| match t {
                MTy::Result(er, _) if *er != MTy::Unknown => Some(*er),
                _ => None,
            });
        let mut ctx = FuseCtx {
            cat: &cat,
            vars,
            next_id,
            fused_count: 0,
            need_ordering: false,
            need_str_lt: false,
            need_st_mi: false,
            need_st_hk: false,
            expected_err,
            synth_pairs: &mut synth_pairs,
            synth_maps: &mut synth_maps,
            synth_mapvecs: &mut synth_mapvecs,
        };
        ctx.lower_block(&mut f.body);
        next_id = ctx.next_id;
        total_fused += ctx.fused_count;
        need_ordering |= ctx.need_ordering;
        need_str_lt |= ctx.need_str_lt;
        need_st_mi |= ctx.need_st_mi;
        need_st_hk |= ctx.need_st_hk;
    }
    for t in &mut prog.tests {
        let mut ctx = FuseCtx {
            cat: &cat,
            vars: Vec::new(),
            next_id,
            fused_count: 0,
            need_ordering: false,
            need_str_lt: false,
            need_st_mi: false,
            need_st_hk: false,
            expected_err: None,
            synth_pairs: &mut synth_pairs,
            synth_maps: &mut synth_maps,
            synth_mapvecs: &mut synth_mapvecs,
        };
        ctx.lower_block(&mut t.body);
        next_id = ctx.next_id;
        total_fused += ctx.fused_count;
        need_ordering |= ctx.need_ordering;
        need_str_lt |= ctx.need_str_lt;
        need_st_mi |= ctx.need_st_mi;
        need_st_hk |= ctx.need_st_hk;
    }

    let mut type_changed = false;
    for f in &mut prog.fns {
        for p in &mut f.params {
            rewrite_iter_types_in_type(&mut p.ty, &mut synth_pairs, &mut synth_maps, &mut synth_mapvecs, &mut type_changed);
        }
        if let Some(r) = &mut f.ret {
            rewrite_iter_types_in_type(r, &mut synth_pairs, &mut synth_maps, &mut synth_mapvecs, &mut type_changed);
        }
        rewrite_types_in_block(&mut f.body, &mut synth_pairs, &mut synth_maps, &mut synth_mapvecs, &mut type_changed);
    }
    for t in &mut prog.tests {
        rewrite_types_in_block(&mut t.body, &mut synth_pairs, &mut synth_maps, &mut synth_mapvecs, &mut type_changed);
    }
    for s in &mut prog.structs {
        for (_, ft) in &mut s.fields {
            rewrite_iter_types_in_type(ft, &mut synth_pairs, &mut synth_maps, &mut synth_mapvecs, &mut type_changed);
        }
    }
    for e in &mut prog.enums {
        for (_, pts) in &mut e.variants {
            for pt in pts {
                rewrite_iter_types_in_type(pt, &mut synth_pairs, &mut synth_maps, &mut synth_mapvecs, &mut type_changed);
            }
        }
    }

    if need_ordering && !prog.enums.iter().any(|e| e.name == "Ordering") {
        prog.enums.push(EnumDef {
            borrowed_port: false,
            tparams: Vec::new(),
            name: "Ordering".to_string(),
            unique: false,
            variants: vec![
                ("Less".to_string(), Vec::new()),
                ("Equal".to_string(), Vec::new()),
                ("Greater".to_string(), Vec::new()),
            ],
            line: 0,
        });
        total_fused += 1;
    }

    let existing_structs: HashSet<String> = prog.structs.iter().map(|s| s.name.clone()).collect();
    for (sname, (a, b)) in synth_pairs {
        if !existing_structs.contains(&sname) {
            let unique = a.holds_unique(&cat.struct_unique) || b.holds_unique(&cat.struct_unique);
            prog.structs.push(StructDef {
                tparams: Vec::new(),
                name: sname,
                unique,
                resource: false,
                closes: None,
                fields: vec![("first".to_string(), a.to_ast_type()), ("second".to_string(), b.to_ast_type())],
                line: 0,
                unwind: None,
                attrs: Vec::new(),
                synth_unwind: false,
            });
        }
    }
    for (sname, (k, v)) in synth_maps {
        if !existing_structs.contains(&sname) {
            let mut fields = vec![("tbl".to_string(), Type { name: "Bytes".to_string(), args: vec![], source: None, region: None })];
            if !FuseCtx::map_uses_inline_st(&k, &v) {
                fields.push(("keys".to_string(), MTy::Vec(Box::new(k)).to_ast_type()));
                fields.push(("vals".to_string(), MTy::Vec(Box::new(v)).to_ast_type()));
            }
            prog.structs.push(StructDef {
                tparams: Vec::new(),
                name: sname,
                unique: true,
                resource: false,
                closes: None,
                fields,
                line: 0,
                unwind: None,
                attrs: Vec::new(),
                synth_unwind: false,
            });
        }
    }
    for (sname, (k, a)) in synth_mapvecs {
        if !existing_structs.contains(&sname) {
            let fields = vec![
                ("tbl".to_string(), Type { name: "Bytes".to_string(), args: vec![], source: None, region: None }),
                ("keys".to_string(), MTy::Vec(Box::new(k)).to_ast_type()),
                ("heads".to_string(), MTy::Vec(Box::new(MTy::Int)).to_ast_type()),
                ("tails".to_string(), MTy::Vec(Box::new(MTy::Int)).to_ast_type()),
                ("next_idx".to_string(), MTy::Vec(Box::new(MTy::Int)).to_ast_type()),
                ("items".to_string(), MTy::Vec(Box::new(a)).to_ast_type()),
            ];
            prog.structs.push(StructDef {
                tparams: Vec::new(),
                name: sname,
                unique: true,
                resource: false,
                closes: None,
                fields,
                line: 0,
                unwind: None,
                attrs: Vec::new(),
                synth_unwind: false,
            });
        }
    }

    let existing_fns: HashSet<String> = prog.fns.iter().map(|f| f.name.clone()).collect();
    let mut append_src = String::new();
    if need_st_mi || need_st_hk {
        append_src.push_str(ITER_ST_COMMON_SRC);
    }
    if need_st_mi {
        append_src.push_str(ITER_ST_MI_SRC);
    }
    if need_st_hk {
        append_src.push_str(ITER_ST_HK_SRC);
    }
    if need_str_lt {
        append_src.push_str(ITER_STR_LT_SRC);
    }
    if !append_src.is_empty() {
        if let Ok(helper_prog) = crate::parser::parse(&append_src) {
            for hf in helper_prog.fns {
                if !existing_fns.contains(&hf.name) {
                    prog.fns.push(hf);
                }
            }
        }
    }
    if type_changed {
        total_fused += 1;
    }
    total_fused
}

fn is_std_iter_stub_fn(f: &FnDef) -> bool {
    const NAMES: &[&str] = &[
        "take", "take_while", "skip", "skip_while", "step_by", "enumerate",
        "zip", "chain", "chunks", "windows", "inspect",
        "fold", "reduce", "for_each", "try_fold", "try_fold_ctx", "try_reduce",
        "try_for_each", "count", "sum", "product", "min", "max",
        "min_by_key", "max_by_key", "find", "find_map", "any", "all",
        "position", "partition", "group_by", "count_by", "index_by", "to_map",
        "sort_by", "sort_by_key", "to_vec", "collect_in",
    ];
    NAMES.contains(&f.name.as_str())
        && f.body.stmts.is_empty()
        && matches!(
            &f.body.tail,
            Some(e) if matches!(&e.kind, ExprKind::Call { name, .. } if name == "exit")
        )
}

/// Builds the static `ErrorMeta` table from built-in errors and `prog.impls`.
fn build_error_meta(prog: &Program) -> HashMap<String, ErrorMeta> {
    let mut map: HashMap<String, ErrorMeta> = builtin_error_meta()
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    for imp in &prog.impls {
        let key = norm_error_name(&imp.type_name);
        map.entry(key).or_insert_with(|| resolve_error_impl_meta(imp));
    }
    map
}

// ----- Match-fused monomorphized trait-method inlining (R-TRT-5 / P-MW-2) -----
//
// Fuses `match step.m(args) { Ok(v) => <returns>, Err(e) => <returns> }` inside non-suspending monomorphized
// generic instances when `Trait::m[T]` is a small, non-suspending, non-recursive `Result`-returning impl with
// `var` parameters. Eliminates both the call frame and the intermediate `Result` struct copies while preserving
// exact semantics; every rewritten instance is re-checked by `checker::check` and `types::check_infer`.

struct FuseCandidate {
    params: Vec<Param>,
    body: Block,
}

fn pat_has_bind(p: &Pat) -> bool {
    match p {
        Pat::Wild | Pat::Lit(..) => false,
        Pat::Bind(n) => n != "_",
        Pat::Variant { binds, .. } => binds.iter().any(|b| b != "_"),
        Pat::Or(ps) | Pat::Nest { subs: ps, .. } => ps.iter().any(pat_has_bind),
    }
}

fn unwrap_result_ctor(e: &Expr) -> Option<(bool, &Expr)> {
    match &e.kind {
        ExprKind::Call { name, args, .. } if args.len() == 1 && (name == "Ok" || name == "Err") => {
            Some((name == "Ok", &args[0]))
        }
        ExprKind::Variant { ty, name, args }
            if args.len() == 1 && (ty.is_empty() || ty == "Result") && (name == "Ok" || name == "Err") =>
        {
            Some((name == "Ok", &args[0]))
        }
        _ => None,
    }
}

fn check_pure_block(b: &Block, self_name: &str, nodes: &mut usize) -> bool {
    for s in &b.stmts {
        *nodes += 1;
        if *nodes > 250 {
            return false;
        }
        let ok = match s {
            Stmt::Let { value, .. }
            | Stmt::Var { value, .. }
            | Stmt::Expr(value)
            | Stmt::Discard(value)
            | Stmt::LetPair { value, .. }
            | Stmt::Assign { value, .. }
            | Stmt::SetVar { value, .. } => check_no_try_expr(value, self_name, nodes),
            Stmt::IndexAssign { index, value, .. } => {
                check_no_try_expr(index, self_name, nodes) && check_no_try_expr(value, self_name, nodes)
            }
            Stmt::Return(..) | Stmt::LetFields { .. } | Stmt::While { .. } | Stmt::Break(_) | Stmt::Continue(_) => false,
        };
        if !ok {
            return false;
        }
    }
    b.tail.as_ref().map_or(true, |t| check_no_try_expr(t, self_name, nodes))
}

fn check_no_try_expr(e: &Expr, self_name: &str, nodes: &mut usize) -> bool {
    *nodes += 1;
    if *nodes > 250 {
        return false;
    }
    match &e.kind {
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Var(_) => true,
        ExprKind::Call { name, args, .. } => name != self_name && args.iter().all(|a| check_no_try_expr(a, self_name, nodes)),
        ExprKind::Variant { args, .. } | ExprKind::VecLit(args) => args.iter().all(|a| check_no_try_expr(a, self_name, nodes)),
        ExprKind::Binary { lhs, rhs, .. } | ExprKind::Index { base: lhs, index: rhs } => {
            check_no_try_expr(lhs, self_name, nodes) && check_no_try_expr(rhs, self_name, nodes)
        }
        ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Field { base: x, .. } | ExprKind::Decode { arg: x, .. } => {
            check_no_try_expr(x, self_name, nodes)
        }
        ExprKind::If { cond, then, els } => {
            check_no_try_expr(cond, self_name, nodes)
                && check_pure_block(then, self_name, nodes)
                && els.as_ref().map_or(true, |b| check_pure_block(b, self_name, nodes))
        }
        ExprKind::Block(b) => check_pure_block(b, self_name, nodes),
        ExprKind::StructLit { fields, .. } => fields.iter().all(|(_, v)| check_no_try_expr(v, self_name, nodes)),
        ExprKind::Method { recv, args, .. } => {
            check_no_try_expr(recv, self_name, nodes) && args.iter().all(|a| check_no_try_expr(a, self_name, nodes))
        }
        ExprKind::Match { scrut, arms } => {
            check_no_try_expr(scrut, self_name, nodes) && arms.iter().all(|a| check_no_try_expr(&a.body, self_name, nodes))
        }
        ExprKind::Is { scrut, pat, .. } => !pat_has_bind(pat) && check_no_try_expr(scrut, self_name, nodes),
        ExprKind::Try(..)
        | ExprKind::TryBlock(_)
        | ExprKind::Spawn { .. }
        | ExprKind::With { .. }
        | ExprKind::Arena { .. }
        | ExprKind::NewIn { .. }
        | ExprKind::StaticCall { .. }
        | ExprKind::Select { .. } => false,
    }
}

fn check_fuse_block(b: &Block, self_name: &str, nodes: &mut usize, is_root: bool) -> bool {
    for s in &b.stmts {
        *nodes += 1;
        if *nodes > 250 {
            return false;
        }
        let ok = match s {
            Stmt::Let { value, .. } | Stmt::Var { value, .. } => match &value.kind {
                ExprKind::Try(inner, conv) => conv.borrow().is_none() && check_no_try_expr(inner, self_name, nodes),
                _ => check_no_try_expr(value, self_name, nodes),
            },
            Stmt::Expr(e) => match &e.kind {
                ExprKind::Try(inner, conv) => conv.borrow().is_none() && check_no_try_expr(inner, self_name, nodes),
                ExprKind::If { cond, then, els } => {
                    check_no_try_expr(cond, self_name, nodes)
                        && check_fuse_block(then, self_name, nodes, false)
                        && els.as_ref().map_or(true, |eb| check_fuse_block(eb, self_name, nodes, false))
                }
                ExprKind::Block(inner) => check_fuse_block(inner, self_name, nodes, false),
                _ => check_no_try_expr(e, self_name, nodes),
            },
            Stmt::Discard(e) => match &e.kind {
                ExprKind::Try(inner, conv) => conv.borrow().is_none() && check_no_try_expr(inner, self_name, nodes),
                _ => check_no_try_expr(e, self_name, nodes),
            },
            Stmt::Return(e, _) => unwrap_result_ctor(e).is_some() && check_no_try_expr(e, self_name, nodes),
            Stmt::LetPair { value, .. } | Stmt::Assign { value, .. } | Stmt::SetVar { value, .. } => {
                check_no_try_expr(value, self_name, nodes)
            }
            Stmt::IndexAssign { index, value, .. } => {
                check_no_try_expr(index, self_name, nodes) && check_no_try_expr(value, self_name, nodes)
            }
            Stmt::LetFields { .. } | Stmt::While { .. } | Stmt::Break(_) | Stmt::Continue(_) => false,
        };
        if !ok {
            return false;
        }
    }
    match &b.tail {
        None => true,
        Some(t) if is_root => check_no_try_expr(t, self_name, nodes),
        Some(_) => false,
    }
}

fn build_fuse_candidate(f: &FnDef) -> Option<FuseCandidate> {
    if !f.name.contains("::") || !f.tparams.is_empty() || !f.attrs.is_empty() || f.nocancel {
        return None;
    }
    if f.effects.as_ref().is_some_and(|es| es.iter().any(|e| e == "Suspend")) {
        return None;
    }
    if !f.ret.as_ref().is_some_and(|t| t.name == "Result" && names_region(t).is_none()) {
        return None;
    }
    if !f.params.iter().any(|p| p.ty.name == "var") || f.params.iter().any(|p| names_region(&p.ty).is_some()) {
        return None;
    }
    let mut nodes = 0usize;
    if !check_fuse_block(&f.body, &f.name, &mut nodes, true) {
        return None;
    }
    Some(FuseCandidate { params: f.params.clone(), body: f.body.clone() })
}

fn is_fresh_rvalue(e: &Expr) -> bool {
    matches!(
        &e.kind,
        ExprKind::Int(..)
            | ExprKind::Float(_)
            | ExprKind::Str(_)
            | ExprKind::Bool(_)
            | ExprKind::Call { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Neg(..)
            | ExprKind::Not(_)
            | ExprKind::BitNot(..)
            | ExprKind::StructLit { .. }
            | ExprKind::Variant { .. }
            | ExprKind::VecLit(_)
    )
}

fn expr_mentions_var(e: &Expr, target: &str) -> bool {
    match &e.kind {
        ExprKind::Var(n) => n == target,
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) => false,
        ExprKind::Call { args, .. } | ExprKind::Spawn { args, .. } | ExprKind::Variant { args, .. } | ExprKind::StaticCall { args, .. } | ExprKind::VecLit(args) => {
            args.iter().any(|a| expr_mentions_var(a, target))
        }
        ExprKind::Binary { lhs, rhs, .. } | ExprKind::Index { base: lhs, index: rhs } => {
            expr_mentions_var(lhs, target) || expr_mentions_var(rhs, target)
        }
        ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Try(x, _) | ExprKind::Field { base: x, .. } | ExprKind::Decode { arg: x, .. } | ExprKind::Is { scrut: x, .. } => {
            expr_mentions_var(x, target)
        }
        ExprKind::If { cond, then, els } => {
            expr_mentions_var(cond, target) || block_mentions_var(then, target) || els.as_ref().is_some_and(|b| block_mentions_var(b, target))
        }
        ExprKind::Block(b) | ExprKind::TryBlock(b) => block_mentions_var(b, target),
        ExprKind::With { value, body, .. } => expr_mentions_var(value, target) || block_mentions_var(body, target),
        ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => fields.iter().any(|(_, v)| expr_mentions_var(v, target)),
        ExprKind::Arena { budget, block, .. } => budget.as_ref().is_some_and(|b| expr_mentions_var(b, target)) || block_mentions_var(block, target),
        ExprKind::Method { recv, args, .. } => expr_mentions_var(recv, target) || args.iter().any(|a| expr_mentions_var(a, target)),
        ExprKind::Match { scrut, arms } => expr_mentions_var(scrut, target) || arms.iter().any(|a| expr_mentions_var(&a.body, target)),
        ExprKind::Select { arms, .. } => arms.iter().any(|a| expr_mentions_var(&a.body, target)),
    }
}

fn block_mentions_var(b: &Block, target: &str) -> bool {
    for s in &b.stmts {
        let hit = match s {
            Stmt::Let { value, .. } | Stmt::Var { value, .. } | Stmt::LetPair { value, .. } | Stmt::LetFields { value, .. } | Stmt::Expr(value) | Stmt::Discard(value) | Stmt::Return(value, _) => {
                expr_mentions_var(value, target)
            }
            Stmt::Assign { base, value, .. } => base == target || expr_mentions_var(value, target),
            Stmt::SetVar { name, value, .. } => name == target || expr_mentions_var(value, target),
            Stmt::IndexAssign { base, index, value, .. } => base == target || expr_mentions_var(index, target) || expr_mentions_var(value, target),
            Stmt::While { cond, body, .. } => expr_mentions_var(cond, target) || block_mentions_var(body, target),
            Stmt::Break(_) | Stmt::Continue(_) => false,
        };
        if hit {
            return true;
        }
    }
    b.tail.as_ref().is_some_and(|t| expr_mentions_var(t, target))
}

fn block_always_returns(b: &Block) -> bool {
    if b.tail.as_ref().is_some_and(|t| expr_always_returns(t)) {
        return true;
    }
    b.stmts.iter().any(|s| match s {
        Stmt::Return(..) => true,
        Stmt::Expr(e) => expr_always_returns(e),
        _ => false,
    })
}

fn expr_always_returns(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Block(b) => block_always_returns(b),
        ExprKind::If { then, els: Some(els), .. } => block_always_returns(then) && block_always_returns(els),
        ExprKind::Match { arms, .. } if !arms.is_empty() => arms.iter().all(|a| expr_always_returns(&a.body)),
        _ => false,
    }
}

fn lookup_rename<'a>(env: &'a [(String, String)], name: &str) -> Option<&'a str> {
    env.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
}

fn fresh_name(site_id: usize, seq: &mut usize, orig: &str) -> String {
    *seq += 1;
    format!("__inl_{}_{}_{}", site_id, *seq, orig)
}

fn rename_pat(p: &mut Pat, env: &mut Vec<(String, String)>, site_id: usize, seq: &mut usize) {
    match p {
        Pat::Wild | Pat::Lit(..) => {}
        Pat::Bind(n) if n != "_" => {
            let f = fresh_name(site_id, seq, n);
            env.push((n.clone(), f.clone()));
            *n = f;
        }
        Pat::Bind(_) => {}
        Pat::Variant { binds, .. } => {
            for b in binds.iter_mut() {
                if b != "_" {
                    let f = fresh_name(site_id, seq, b);
                    env.push((b.clone(), f.clone()));
                    *b = f;
                }
            }
        }
        Pat::Or(ps) | Pat::Nest { subs: ps, .. } => {
            for sub in ps.iter_mut() {
                rename_pat(sub, env, site_id, seq);
            }
        }
    }
}

fn rename_expr(e: &mut Expr, env: &mut Vec<(String, String)>, site_id: usize, seq: &mut usize) {
    match &mut e.kind {
        ExprKind::Var(n) => {
            if let Some(r) = lookup_rename(env, n) {
                *n = r.to_string();
            }
        }
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) => {}
        ExprKind::Call { args, .. } | ExprKind::Variant { args, .. } | ExprKind::VecLit(args) => {
            for a in args.iter_mut() {
                rename_expr(a, env, site_id, seq);
            }
        }
        ExprKind::Binary { lhs, rhs, .. } | ExprKind::Index { base: lhs, index: rhs } => {
            rename_expr(lhs, env, site_id, seq);
            rename_expr(rhs, env, site_id, seq);
        }
        ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Field { base: x, .. } | ExprKind::Decode { arg: x, .. } | ExprKind::Is { scrut: x, .. } => {
            rename_expr(x, env, site_id, seq);
        }
        ExprKind::Try(x, _) => rename_expr(x, env, site_id, seq),
        ExprKind::If { cond, then, els } => {
            rename_expr(cond, env, site_id, seq);
            let m = env.len();
            rename_block(then, env, site_id, seq);
            env.truncate(m);
            if let Some(b) = els {
                let m = env.len();
                rename_block(b, env, site_id, seq);
                env.truncate(m);
            }
        }
        ExprKind::Block(b) | ExprKind::TryBlock(b) => {
            let m = env.len();
            rename_block(b, env, site_id, seq);
            env.truncate(m);
        }
        ExprKind::StructLit { fields, .. } => {
            for (_, v) in fields.iter_mut() {
                rename_expr(v, env, site_id, seq);
            }
        }
        ExprKind::Method { recv, args, .. } => {
            rename_expr(recv, env, site_id, seq);
            for a in args.iter_mut() {
                rename_expr(a, env, site_id, seq);
            }
        }
        ExprKind::Match { scrut, arms } => {
            rename_expr(scrut, env, site_id, seq);
            for a in arms.iter_mut() {
                let m = env.len();
                rename_pat(&mut a.pat, env, site_id, seq);
                rename_expr(&mut a.body, env, site_id, seq);
                env.truncate(m);
            }
        }
        ExprKind::Spawn { .. }
        | ExprKind::With { .. }
        | ExprKind::Arena { .. }
        | ExprKind::NewIn { .. }
        | ExprKind::StaticCall { .. }
        | ExprKind::Select { .. } => {}
    }
}

fn rename_block(b: &mut Block, env: &mut Vec<(String, String)>, site_id: usize, seq: &mut usize) {
    let mark = env.len();
    for s in b.stmts.iter_mut() {
        match s {
            Stmt::Let { name, value, .. } | Stmt::Var { name, value, .. } => {
                rename_expr(value, env, site_id, seq);
                if name != "_" {
                    let f = fresh_name(site_id, seq, name);
                    env.push((name.clone(), f.clone()));
                    *name = f;
                }
            }
            Stmt::LetPair { tx, rx, value, .. } => {
                rename_expr(value, env, site_id, seq);
                if tx != "_" {
                    let f = fresh_name(site_id, seq, tx);
                    env.push((tx.clone(), f.clone()));
                    *tx = f;
                }
                if rx != "_" {
                    let f = fresh_name(site_id, seq, rx);
                    env.push((rx.clone(), f.clone()));
                    *rx = f;
                }
            }
            Stmt::Assign { base, value, .. } => {
                rename_expr(value, env, site_id, seq);
                if let Some(r) = lookup_rename(env, base) {
                    *base = r.to_string();
                }
            }
            Stmt::SetVar { name, value, .. } => {
                rename_expr(value, env, site_id, seq);
                if let Some(r) = lookup_rename(env, name) {
                    *name = r.to_string();
                }
            }
            Stmt::IndexAssign { base, index, value, .. } => {
                rename_expr(index, env, site_id, seq);
                rename_expr(value, env, site_id, seq);
                if let Some(r) = lookup_rename(env, base) {
                    *base = r.to_string();
                }
            }
            Stmt::Expr(e) | Stmt::Discard(e) | Stmt::Return(e, _) => rename_expr(e, env, site_id, seq),
            Stmt::LetFields { .. } | Stmt::While { .. } | Stmt::Break(_) | Stmt::Continue(_) => {}
        }
    }
    if let Some(t) = b.tail.as_mut() {
        rename_expr(t, env, site_id, seq);
    }
    env.truncate(mark);
}

fn push_bind_and_run(out: &mut Vec<Stmt>, bind: &str, val: Expr, body: &Expr, line: usize) {
    out.push(Stmt::Let { name: bind.to_string(), ty: None, value: val, line });
    match &body.kind {
        ExprKind::Block(bb) => {
            out.extend(bb.stmts.iter().cloned());
            if let Some(t) = &bb.tail {
                out.push(Stmt::Expr((**t).clone()));
            }
        }
        _ => out.push(Stmt::Expr(body.clone())),
    }
}

fn make_try_match(inner: Expr, ok_bind: &str, ok_expr: Expr, err_bind: &str, err_body: &Expr, line: usize) -> Expr {
    Expr {
        line,
        kind: ExprKind::Match {
            scrut: Box::new(inner),
            arms: vec![
                Arm {
                    pat: Pat::Variant { ty: "Result".to_string(), name: "Ok".to_string(), binds: vec![ok_bind.to_string()] },
                    body: ok_expr,
                    line,
                },
                Arm {
                    pat: Pat::Variant { ty: "Result".to_string(), name: "Err".to_string(), binds: vec![err_bind.to_string()] },
                    body: err_body.clone(),
                    line,
                },
            ],
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn fuse_body_block(b: Block, ok_bind: &str, ok_body: &Expr, err_bind: &str, err_body: &Expr, is_root: bool, site_id: usize, seq: &mut usize) -> Block {
    let mut out = Vec::with_capacity(b.stmts.len() + 2);
    for s in b.stmts {
        match s {
            Stmt::Return(e, line) => {
                if let Some((is_ok, inner)) = unwrap_result_ctor(&e) {
                    if is_ok {
                        push_bind_and_run(&mut out, ok_bind, inner.clone(), ok_body, line);
                    } else {
                        push_bind_and_run(&mut out, err_bind, inner.clone(), err_body, line);
                    }
                } else {
                    out.push(Stmt::Return(e, line));
                }
            }
            Stmt::Expr(Expr { line, kind: ExprKind::Try(inner, _) })
            | Stmt::Discard(Expr { line, kind: ExprKind::Try(inner, _) }) => {
                let unit = Expr { line, kind: ExprKind::Block(Block { stmts: Vec::new(), tail: None }) };
                out.push(Stmt::Expr(make_try_match(*inner, "_", unit, err_bind, err_body, line)));
            }
            Stmt::Let { name, ty, value: Expr { line, kind: ExprKind::Try(inner, _) }, line: sline } => {
                let v = fresh_name(site_id, seq, "ok");
                let m = make_try_match(*inner, &v, Expr { line, kind: ExprKind::Var(v.clone()) }, err_bind, err_body, line);
                out.push(Stmt::Let { name, ty, value: m, line: sline });
            }
            Stmt::Var { name, ty, value: Expr { line, kind: ExprKind::Try(inner, _) }, line: sline } => {
                let v = fresh_name(site_id, seq, "ok");
                let m = make_try_match(*inner, &v, Expr { line, kind: ExprKind::Var(v.clone()) }, err_bind, err_body, line);
                out.push(Stmt::Var { name, ty, value: m, line: sline });
            }
            Stmt::Expr(Expr { line, kind: ExprKind::If { cond, then, els } }) => {
                let nt = fuse_body_block(then, ok_bind, ok_body, err_bind, err_body, false, site_id, seq);
                let ne = els.map(|eb| fuse_body_block(eb, ok_bind, ok_body, err_bind, err_body, false, site_id, seq));
                out.push(Stmt::Expr(Expr { line, kind: ExprKind::If { cond, then: nt, els: ne } }));
            }
            Stmt::Expr(Expr { line, kind: ExprKind::Block(inner) }) => {
                let nb = fuse_body_block(inner, ok_bind, ok_body, err_bind, err_body, false, site_id, seq);
                out.push(Stmt::Expr(Expr { line, kind: ExprKind::Block(nb) }));
            }
            other => out.push(other),
        }
    }
    let tail = match b.tail {
        Some(t) if is_root => {
            let line = t.line;
            if let Some((is_ok, inner)) = unwrap_result_ctor(&t) {
                if is_ok {
                    push_bind_and_run(&mut out, ok_bind, inner.clone(), ok_body, line);
                } else {
                    push_bind_and_run(&mut out, err_bind, inner.clone(), err_body, line);
                }
                None
            } else {
                let m = make_try_match(*t, ok_bind, ok_body.clone(), err_bind, err_body, line);
                out.push(Stmt::Expr(m));
                None
            }
        }
        other => other,
    };
    Block { stmts: out, tail }
}

fn extract_result_arms(arms: &[Arm]) -> Option<(&str, &Expr, &str, &Expr)> {
    if arms.len() != 2 {
        return None;
    }
    let mut ok: Option<(&str, &Expr)> = None;
    let mut err: Option<(&str, &Expr)> = None;
    for a in arms {
        if let Pat::Variant { ty, name, binds } = &a.pat {
            if (ty.is_empty() || ty == "Result") && binds.len() == 1 {
                if name == "Ok" {
                    ok = Some((binds[0].as_str(), &a.body));
                } else if name == "Err" {
                    err = Some((binds[0].as_str(), &a.body));
                }
            }
        }
    }
    let ((ob, oe), (eb, ee)) = (ok?, err?);
    if !expr_always_returns(oe) || !expr_always_returns(ee) {
        return None;
    }
    Some((ob, oe, eb, ee))
}

fn try_build_fused(
    cand: &FuseCandidate,
    args: &[Expr],
    arms: &[Arm],
    line: usize,
    site_counter: &mut usize,
) -> Option<Block> {
    if cand.params.len() != args.len() {
        return None;
    }
    let (ok_bind, ok_body, err_bind, err_body) = extract_result_arms(arms)?;
    let mut var_names: HashSet<&str> = HashSet::new();
    for (p, a) in cand.params.iter().zip(args.iter()) {
        if p.ty.name == "var" {
            let ExprKind::Var(v) = &a.kind else { return None };
            if !var_names.insert(v.as_str()) {
                return None;
            }
        }
    }
    let mut direct_var: Vec<bool> = vec![false; cand.params.len()];
    for (i, (p, a)) in cand.params.iter().zip(args.iter()).enumerate() {
        if p.ty.name == "var" {
            direct_var[i] = true;
        } else if p.ty.name == "borrow" {
            if let ExprKind::Var(v) = &a.kind {
                let used_elsewhere = var_names.contains(v.as_str())
                    || args.iter().enumerate().any(|(j, other)| j != i && expr_mentions_var(other, v));
                if !used_elsewhere {
                    direct_var[i] = true;
                } else {
                    return None;
                }
            } else if !is_fresh_rvalue(a) {
                return None;
            }
        }
    }
    *site_counter += 1;
    let site_id = *site_counter;
    let mut seq = 0usize;
    let mut env: Vec<(String, String)> = Vec::new();
    let mut prefix: Vec<Stmt> = Vec::new();
    for ((p, arg), is_direct) in cand.params.iter().zip(args.iter()).zip(direct_var.into_iter()) {
        if is_direct {
            let ExprKind::Var(v) = &arg.kind else { unreachable!() };
            env.push((p.name.clone(), v.clone()));
        } else {
            let f = fresh_name(site_id, &mut seq, &p.name);
            prefix.push(Stmt::Let { name: f.clone(), ty: None, value: arg.clone(), line });
            env.push((p.name.clone(), f));
        }
    }
    let mut body = cand.body.clone();
    rename_block(&mut body, &mut env, site_id, &mut seq);
    let mut fused = fuse_body_block(body, ok_bind, ok_body, err_bind, err_body, true, site_id, &mut seq);
    if !prefix.is_empty() {
        prefix.extend(fused.stmts);
        fused.stmts = prefix;
    }
    Some(fused)
}

fn fuse_matches_block(b: &mut Block, cands: &HashMap<String, FuseCandidate>, caller: &str, site_counter: &mut usize) {
    for s in b.stmts.iter_mut() {
        match s {
            Stmt::Expr(e) | Stmt::Discard(e) | Stmt::Let { value: e, .. } | Stmt::Var { value: e, .. } | Stmt::Assign { value: e, .. } | Stmt::SetVar { value: e, .. } | Stmt::Return(e, _) | Stmt::LetPair { value: e, .. } | Stmt::LetFields { value: e, .. } => {
                fuse_matches_expr(e, cands, caller, site_counter);
            }
            Stmt::IndexAssign { index, value, .. } => {
                fuse_matches_expr(index, cands, caller, site_counter);
                fuse_matches_expr(value, cands, caller, site_counter);
            }
            Stmt::While { cond, body, .. } => {
                fuse_matches_expr(cond, cands, caller, site_counter);
                fuse_matches_block(body, cands, caller, site_counter);
            }
            Stmt::Break(_) | Stmt::Continue(_) => {}
        }
    }
    if let Some(t) = b.tail.as_mut() {
        fuse_matches_expr(t, cands, caller, site_counter);
    }
    // Also handle templower's `let __t = call(args); match __t { Ok => .., Err => .. }` pair.
    let mut i = 0;
    while i + 1 < b.stmts.len() {
        let fused = match (&b.stmts[i], &b.stmts[i + 1]) {
            (
                Stmt::Let { name: tmp, value: Expr { line, kind: ExprKind::Call { name: cname, args, .. } }, .. },
                Stmt::Expr(Expr { kind: ExprKind::Match { scrut: box_s, arms }, .. }),
            ) if cname != caller => match (&box_s.kind, cands.get(cname)) {
                (ExprKind::Var(sv), Some(cand)) if sv == tmp => {
                    let tail_uses = b.stmts[i + 2..].iter().any(|st| match st {
                        Stmt::Let { value, .. } | Stmt::Var { value, .. } | Stmt::Expr(value) | Stmt::Discard(value) | Stmt::Return(value, _) | Stmt::Assign { value, .. } | Stmt::SetVar { value, .. } | Stmt::LetPair { value, .. } | Stmt::LetFields { value, .. } => expr_mentions_var(value, tmp),
                        Stmt::IndexAssign { base, index, value, .. } => base == tmp || expr_mentions_var(index, tmp) || expr_mentions_var(value, tmp),
                        Stmt::While { cond, body, .. } => expr_mentions_var(cond, tmp) || block_mentions_var(body, tmp),
                        Stmt::Break(_) | Stmt::Continue(_) => false,
                    }) || b.tail.as_ref().is_some_and(|t| expr_mentions_var(t, tmp));
                    if tail_uses {
                        None
                    } else {
                        try_build_fused(cand, args, arms, *line, site_counter).map(|blk| (*line, blk))
                    }
                }
                _ => None,
            },
            _ => None,
        };
        if let Some((line, blk)) = fused {
            b.stmts[i] = Stmt::Expr(Expr { line, kind: ExprKind::Block(blk) });
            b.stmts.remove(i + 1);
        }
        i += 1;
    }
}

fn fuse_matches_expr(e: &mut Expr, cands: &HashMap<String, FuseCandidate>, caller: &str, site_counter: &mut usize) {
    match &mut e.kind {
        ExprKind::Arena { block, .. } | ExprKind::Block(block) | ExprKind::TryBlock(block) => {
            fuse_matches_block(block, cands, caller, site_counter);
        }
        ExprKind::If { then, els, .. } => {
            fuse_matches_block(then, cands, caller, site_counter);
            if let Some(eb) = els {
                fuse_matches_block(eb, cands, caller, site_counter);
            }
        }
        ExprKind::With { body, .. } => fuse_matches_block(body, cands, caller, site_counter),
        ExprKind::Match { scrut, arms } => {
            for a in arms.iter_mut() {
                fuse_matches_expr(&mut a.body, cands, caller, site_counter);
            }
            if let ExprKind::Call { name, args, .. } = &scrut.kind {
                if name != caller {
                    if let Some(cand) = cands.get(name) {
                        if let Some(blk) = try_build_fused(cand, args, arms, e.line, site_counter) {
                            e.kind = ExprKind::Block(blk);
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

fn fuse_mono_trait_matches(fns: &mut [FnDef], instances: &BTreeMap<String, (String, Vec<Type>)>) {
    let mut cands: HashMap<String, FuseCandidate> = HashMap::new();
    for f in fns.iter() {
        if let Some(c) = build_fuse_candidate(f) {
            cands.insert(f.name.clone(), c);
        }
    }
    if cands.is_empty() {
        return;
    }
    let mut site_counter = 0usize;
    for f in fns.iter_mut() {
        if !instances.contains_key(&f.name) {
            continue;
        }
        if f.effects.as_ref().is_some_and(|es| es.iter().any(|e| e == "Suspend")) {
            continue;
        }
        let caller = f.name.clone();
        fuse_matches_block(&mut f.body, &cands, &caller, &mut site_counter);
    }
}

/// Monomorphizes the program in place: non-generic functions and tests are rewritten, each needed instance of a generic
/// function is added, and the generic functions are removed. Returns the instance counts for `--emit-mono-stats`.
pub fn monomorphize(prog: &mut Program) -> MonoStats {
    lower_dyn(prog);
    let has_closures_or_hofs = has_lambdas_or_hofs(prog);
    if has_closures_or_hofs {
        inline_tmp_lambdas(prog);
    }
    let mut base_inferred: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if has_closures_or_hofs {
        base_inferred = crate::checker::check(prog).inferred;
    }

    let empty = HashMap::new();
    let error_meta = build_error_meta(prog);
    let user_shadowed: HashSet<String> = prog
        .fns
        .iter()
        .filter(|f| is_error_meta_intrinsic(&f.name) && !is_synthetic_error_meta_fn(f))
        .map(|f| f.name.clone())
        .collect();
    let mut fn_defs: HashMap<String, FnDef> = HashMap::new();
    let mut generic: HashMap<String, FnDef> = HashMap::new();
    let mut generic_tparams: HashMap<String, Vec<String>> = HashMap::new();
    let mut generic_order: Vec<String> = Vec::new();
    let mut hof_eff_vars: HashMap<String, HashSet<String>> = HashMap::new();
    let mut eff_only_hof_order: Vec<String> = Vec::new();

    for f in &prog.fns {
        if is_std_iter_stub_fn(f) {
            continue;
        }
        fn_defs.insert(f.name.clone(), f.clone());
        let evs = fn_eff_vars_mono(f);
        let value_tps: Vec<String> = f.tparams.iter().filter(|t| !evs.contains(&t.name)).map(|t| t.name.clone()).collect();
        if !value_tps.is_empty() {
            generic.insert(f.name.clone(), f.clone());
            generic_tparams.insert(f.name.clone(), value_tps);
            if !is_synthetic_error_meta_fn(f) {
                generic_order.push(f.name.clone());
            }
            if !evs.is_empty() {
                hof_eff_vars.insert(f.name.clone(), evs);
            }
        } else if !evs.is_empty() {
            hof_eff_vars.insert(f.name.clone(), evs);
            eff_only_hof_order.push(f.name.clone());
        }
    }

    let mut converts: HashMap<(String, String), String> = HashMap::new();
    for c in &prog.converts {
        if c.has_method {
            let norm = |s: &str| if s == "Str" { "String".to_string() } else { s.to_string() };
            converts.insert((norm(&c.from), norm(&c.to)), format!("convert[{},{}]", c.from, c.to));
        }
    }
    let struct_fields: HashMap<String, HashMap<String, Type>> = prog
        .structs
        .iter()
        .map(|s| (s.name.clone(), s.fields.iter().cloned().collect()))
        .collect();
    let enum_variants: HashMap<String, HashMap<String, Vec<Type>>> = prog
        .enums
        .iter()
        .map(|e| (e.name.clone(), e.variants.iter().cloned().collect()))
        .collect();

    // instance name -> (generic name, type arguments), and the instances still to be made.
    let mut instances: BTreeMap<String, (String, Vec<Type>)> = BTreeMap::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    let mut fns: Vec<FnDef> = Vec::new();
    let mut spawn_rewrites = 0usize;
    for mut f in std::mem::take(&mut prog.fns) {
        if is_std_iter_stub_fn(&f) || generic.contains_key(&f.name) {
            continue;
        }
        if hof_eff_vars.contains_key(&f.name) {
            f.tparams.clear();
        }
        let (reqs, sr) = rewrite_body(&f.params, &mut f.body, &empty, &error_meta, &user_shadowed, &fn_defs, &generic_tparams, &converts, &struct_fields, &enum_variants);
        spawn_rewrites += sr;
        ask(reqs, &mut instances, &mut queue);
        fns.push(f);
    }
    for t in prog.tests.iter_mut() {
        let (reqs, sr) = rewrite_body(&[], &mut t.body, &empty, &error_meta, &user_shadowed, &fn_defs, &generic_tparams, &converts, &struct_fields, &enum_variants);
        spawn_rewrites += sr;
        ask(reqs, &mut instances, &mut queue);
    }

    while let Some(iname) = queue.pop_front() {
        let (gname, targs) = instances[&iname].clone();
        if gname == PATTERN_READ {
            fns.push(pattern_read(iname, targs[0].clone()));
            continue;
        }
        let g = &generic[&gname];
        let value_tps = &generic_tparams[&gname];
        let env: HashMap<String, Type> = value_tps.iter().cloned().zip(targs.iter().cloned()).collect();
        let mut f = g.clone();
        f.name = iname.clone();
        f.tparams = Vec::new();
        for p in f.params.iter_mut() {
            p.ty = subst_type(&p.ty, &env);
        }
        f.ret = f.ret.as_ref().map(|t| subst_type(t, &env));
        let (reqs, sr) = rewrite_body(&f.params, &mut f.body, &env, &error_meta, &user_shadowed, &fn_defs, &generic_tparams, &converts, &struct_fields, &enum_variants);
        spawn_rewrites += sr;
        ask(reqs, &mut instances, &mut queue);
        if let Some(evs) = hof_eff_vars.get(&gname).cloned() {
            hof_eff_vars.insert(iname, evs);
        }
        fns.push(f);
    }
    fuse_mono_trait_matches(&mut fns, &instances);
    prog.fns = fns;

    let fused_count = fuse_chains(prog);

    if !has_lambdas_or_hofs(prog) {
        let mut generics = Vec::new();
        for g in generic_order {
            let n = instances.values().filter(|(name, _)| *name == g).count();
            generics.push((g, n));
        }
        return MonoStats { generics, total: instances.len() + fused_count + spawn_rewrites };
    }

    let mut lam_metas: HashMap<String, Vec<LamCaptureMeta>> = HashMap::new();
    let lifted_count = lift_lambdas_in_prog(prog, &mut lam_metas);
    let fn_effects = collect_direct_effects(prog, &base_inferred, &hof_eff_vars);
    let hof_spec_counts = specialize_hofs(prog, &lam_metas, &fn_effects, &hof_eff_vars);
    let eff_spec_count = specialize_effect_vars_in_escaping_hofs(prog, &fn_effects, &hof_eff_vars);
    let defun_count = defunctionalize_escaping_closures(prog, &lam_metas, &fn_effects);

    // Aggregate counts: generic functions whose monomorphized instances were further HOF-specialized report their
    // concrete specialized count; non-generic specialized HOFs report their specialization count too.
    let mut generics = Vec::new();
    let mut accounted_hofs: HashSet<String> = HashSet::new();
    let mut total_instances = 0usize;
    for g in &generic_order {
        let inst_names: Vec<String> = instances
            .iter()
            .filter(|(_, (name, _))| name == g)
            .map(|(iname, _)| iname.clone())
            .collect();
        let mut n = 0usize;
        for iname in &inst_names {
            if let Some(&sc) = hof_spec_counts.get(iname) {
                n += sc;
                accounted_hofs.insert(iname.clone());
            } else {
                n += 1;
            }
        }
        generics.push((g.clone(), n));
        total_instances += n;
    }
    for (hname, &sc) in &hof_spec_counts {
        if !accounted_hofs.contains(hname) && !generic.contains_key(hname) {
            generics.push((hname.clone(), sc));
            total_instances += sc;
        }
    }
    for e_hof in &eff_only_hof_order {
        if !hof_spec_counts.contains_key(e_hof) && !generics.iter().any(|(n, _)| n == e_hof) {
            generics.push((e_hof.clone(), 0));
        }
    }
    MonoStats {
        generics,
        total: total_instances + lifted_count + fused_count + eff_spec_count + defun_count + spawn_rewrites,
    }
}

/// The per-function stats text of `--emit-mono-stats`: one line per generic function, then the total.
pub fn stats_text(s: &MonoStats) -> String {
    let mut out = String::new();
    for (g, n) in &s.generics {
        out.push_str(&format!("{}: {} instance(s)\n", g, n));
    }
    out.push_str(&format!("total: {} instance(s)\n", s.total));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse;

    /// The program after the front end (checks, then monomorphization), and the stats.
    fn lowered(src: &str) -> (Program, MonoStats) {
        let (prog, _, stats) = crate::front_end_mono(parse(src).unwrap()).expect("the front end accepts the program");
        (prog, stats)
    }

    const ORD: &str = "trait Ord {\n    fn le(self, other: Self): Bool;\n}\nimpl Ord for Int {\n    fn le(self, other: Self): Bool { self <= other }\n}\nstruct Name { n: Int }\nimpl Ord for Name {\n    fn le(self, other: Self): Bool { self.n <= other.n }\n}\nfn max[T: Ord](a: T, b: T): T {\n    if a.le(b) { b } else { a }\n}\n";

    #[test]
    fn calls_at_one_type_share_one_instance() {
        let (prog, stats) = lowered(&format!("{}pub fn main() {{\n    print(max(1, 2));\n    print(max(3, 4));\n}}\n", ORD));
        assert_eq!(stats.total, 1);
        assert_eq!(stats.generics, vec![("max".to_string(), 1)]);
        assert!(prog.fns.iter().any(|f| f.name == "max[Int]"));
        assert!(prog.fns.iter().all(|f| f.name != "max" && f.tparams.is_empty()));
    }

    #[test]
    fn dyn_coercion_and_method_call_become_the_enum_and_a_match() {
        let src = "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nstruct Circle { r: Int }\nimpl Shape for Circle {\n    fn area(borrow self): Int { self.r }\n}\nfn size(s: dyn Shape): Int {\n    s.area()\n}\npub fn main() {\n    print(size(Circle{r: 2}));\n}\n";
        let (prog, _) = lowered(src);
        let e = prog.enums.iter().find(|e| e.name == "Shape$dyn").expect("the enum of the sealed trait");
        assert_eq!(e.variants.len(), 1);
        let size = prog.fns.iter().find(|f| f.name == "size").expect("size");
        assert_eq!(size.params[0].ty.name, "Shape$dyn");
        let body = format!("{:?}", size.body);
        assert!(body.contains("Match") && body.contains("Shape::area[Circle]"), "{}", body);
        let main = prog.fns.iter().find(|f| f.name == "main").expect("main");
        assert!(format!("{:?}", main.body).contains("Variant { ty: \"Shape$dyn\", name: \"Circle\""), "{:?}", main.body);
    }

    /// Lane 454 (B-870): a pattern the user wrote with the trait name (`Shape::Circle(c)`, in a `match` arm and in an `is`)
    /// names the enum `lower_dyn` made, like the arms it generates; an unqualified arm stays empty and an ordinary enum
    /// that has a variant named like an implementor keeps its own name.
    #[test]
    fn qual454_qualified_arm_and_is_name_the_dyn_enum() {
        let src = "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nstruct Circle { r: Int }\nstruct Sq { s: Int }\nimpl Shape for Circle {\n    fn area(borrow self): Int { self.r }\n}\nimpl Shape for Sq {\n    fn area(borrow self): Int { self.s }\n}\nenum E { Circle(Int), Other }\nfn q(x: dyn Shape): Int {\n    match x {\n        Shape::Circle(c) => c.r,\n        Shape::Sq(s) => s.s,\n    }\n}\nfn u(x: dyn Shape): Int {\n    match x {\n        Circle(c) => c.r,\n        Sq(s) => s.s,\n    }\n}\nfn t(x: dyn Shape): Bool { x is Shape::Circle(_) }\nfn e(x: E): Int {\n    match x {\n        E::Circle(n) => n,\n        E::Other => 0,\n    }\n}\npub fn main() {\n    print(q(Circle{r: 1}) + u(Sq{s: 2}) + e(E::Other));\n    print(t(Circle{r: 1}));\n}\n";
        let (prog, _) = lowered(src);
        let body = |name: &str| format!("{:?}", prog.fns.iter().find(|f| f.name == name).expect(name).body);
        let q = body("q");
        assert!(q.contains("Variant { ty: \"Shape$dyn\", name: \"Circle\"") && q.contains("Variant { ty: \"Shape$dyn\", name: \"Sq\""), "{}", q);
        assert!(!q.contains("ty: \"Shape\""), "{}", q);
        let u = body("u");
        assert!(u.contains("Variant { ty: \"\", name: \"Circle\"") && !u.contains("Shape$dyn"), "an unqualified arm stays empty: {}", u);
        let t = body("t");
        assert!(t.contains("Variant { ty: \"Shape$dyn\", name: \"Circle\"") && !t.contains("ty: \"Shape\""), "{}", t);
        let e = body("e");
        assert!(e.contains("Variant { ty: \"E\", name: \"Circle\"") && !e.contains("Shape$dyn"), "an ordinary enum keeps its own name: {}", e);
    }

    /// Lane 454, found by the Opus pass: an enum that has the name of a sealed trait keeps its own arms (the name is ambiguous, so the
    /// rewrite skips it, as the base did).
    #[test]
    fn qual454_enum_named_like_the_trait_keeps_its_arms() {
        let src = "sealed trait Shape {\n    fn area(borrow self): Int;\n}\nstruct Sq { side: Int }\nimpl Shape for Sq {\n    fn area(borrow self): Int { self.side }\n}\nenum Shape { Sq(Int), Ci }\nfn f(x: Shape): Int {\n    match x {\n        Shape::Sq(n) => n,\n        Shape::Ci => 0,\n    }\n}\npub fn main() {\n    print(f(Shape::Sq(4)));\n}\n";
        let (prog, _) = lowered(src);
        let f = format!("{:?}", prog.fns.iter().find(|f| f.name == "f").expect("f").body);
        assert!(f.contains("Variant { ty: \"Shape\", name: \"Sq\"") && !f.contains("Shape$dyn"), "{}", f);
    }

    #[test]
    fn two_types_make_two_instances_and_the_bound_method_is_the_impl() {
        let (prog, stats) = lowered(&format!("{}pub fn main() {{\n    print(max(1, 2));\n    print(max(Name{{n: 5}}, Name{{n: 3}}).n);\n}}\n", ORD));
        assert_eq!(stats.total, 2);
        assert_eq!(stats.generics, vec![("max".to_string(), 2)]);
        let inst = prog.fns.iter().find(|f| f.name == "max[Name]").expect("the Name instance");
        assert!(format!("{:?}", inst.body).contains("Ord::le[Name]"), "{:?}", inst.body);
    }

    #[test]
    fn registry_becomes_a_match_of_direct_calls() {
        let src = "struct Req { n: Int }\nstruct Resp { v: Int }\nfn produce(r: borrow Req): Resp { Resp{v: r.n + 1} }\nregistry R: Registry[Int, fn(borrow Req): Resp] { 1 => produce };\npub fn main() {\n    let r = Req{n: 1};\n    match R.call(1, r) {\n        Some(x) => print(x.v),\n        None => print(0),\n    }\n}\n";
        let (prog, _) = lowered(src);
        let call = prog.fns.iter().find(|f| f.name == "R$call").expect("the generated function");
        let body = format!("{:?}", call.body);
        assert!(body.contains("name: \"produce\"") && body.contains("name: \"Some\""), "{}", body);
        assert!(!prog.enums.iter().any(|e| e.name.starts_with("Option")), "the builtin Option replaces the synthetic enum");
        assert_eq!(call.ret.as_ref().map(|t| t.name.as_str()), Some("Option"));
        let main = prog.fns.iter().find(|f| f.name == "main").expect("main");
        assert!(format!("{:?}", main.body).contains("name: \"R$call\""), "{:?}", main.body);
    }

    // ----- Lane 450 (B-654): the generated `R$call` never names a region -----

    /// True when `t`, or any type argument of it, names a region.
    fn names_a_region(t: &Type) -> bool {
        t.region.is_some() || t.args.iter().any(names_a_region)
    }

    #[test]
    fn reg450_generated_call_has_no_region_in_any_parameter_or_result() {
        let src = "struct Req { n: Int }\nstruct Resp { v: Int }\nfn produce(r: borrow Req): Resp { Resp{v: r.n + 1} }\nfn fetch(r: borrow Req): Resp with Net { Resp{v: r.n * 10} }\nregistry R: Registry[Int, fn(borrow Req): Resp with Net] {\n    1 => produce,\n    2 => fetch,\n};\npub fn main() with Net {\n    let r = Req{n: 1};\n    match R.call(1, r) {\n        Some(x) => print(x.v),\n        None => print(0),\n    }\n}\n";
        let (prog, _) = lowered(src);
        let call = prog.fns.iter().find(|f| f.name == "R$call").expect("the generated function");
        assert_eq!(call.params.len(), 2);
        assert!(call.params.iter().all(|p| !names_a_region(&p.ty)), "{:?}", call.params);
        assert!(call.ret.as_ref().is_some_and(|t| !names_a_region(t)), "{:?}", call.ret);
        assert_eq!(call.effects.as_ref().map(|e| e.len()), Some(1));
    }

    #[test]
    fn reg450_same_shape_still_ignores_the_region_and_the_source() {
        let plain = Type { name: "Node".to_string(), args: Vec::new(), source: None, region: None };
        let placed = Type { name: "Node".to_string(), args: Vec::new(), source: Some("a".to_string()), region: Some("a".to_string()) };
        assert!(same_shape(&plain, &placed), "same_shape keeps its meaning; the region is refused by lower_registries");
        assert_eq!(names_region(&placed), Some("a".to_string()));
        assert_eq!(names_region(&plain), None);
        let inner = Type { name: "Option".to_string(), args: vec![placed.clone()], source: None, region: None };
        assert_eq!(names_region(&inner), Some("a".to_string()));
    }
}

// Expand named type constructors before pattern lowering. Each concrete definition is
// subsequently checked by the same ownership, resource and trait checks as a handwritten one.
pub(crate) mod data {
    use super::*;
    use crate::parser::{mark_explicit_type_arg, strip_explicit_marker, TraitDef, TraitImpl};

    type Bindings = HashMap<String, Type>;
    #[derive(Default)]
    struct Templates {
        records: HashMap<String, StructDef>,
        enums: HashMap<String, EnumDef>,
        traits: HashMap<String, TraitDef>,
        functions: HashMap<String, FnDef>,
        impls: Vec<(TraitImpl, Vec<FnDef>)>,
        unwinds: HashMap<String, FnDef>,
    }

    #[derive(Default)]
    struct Requests {
        queue: VecDeque<(Type, usize, usize)>,
        seen: HashMap<String, Type>,
        obligations: Vec<(Type, String, usize)>,
        errors: Vec<String>,
    }

    // The expression AST stores constructor heads as strings. Split only commas
    // at the current nesting level so that e.g. A[B[Int,Int],C] has two arguments.
    pub(crate) fn head(name: &str) -> Type {
        let Some((base, rest)) = name.split_once('[') else {
            return simple_type(name, vec![]);
        };
        let Some(body) = rest.strip_suffix(']') else {
            return simple_type(name, vec![]);
        };
        let mut args = Vec::new();
        let mut start = 0;
        let mut depth = 0;
        for (i, c) in body.char_indices() {
            match c {
                '[' => depth += 1,
                ']' => depth -= 1,
                ',' if depth == 0 => {
                    args.push(head(&body[start..i]));
                    start = i + 1;
                }
                _ => {}
            }
        }
        args.push(head(&body[start..]));
        simple_type(base, args)
    }

    fn mangled(t: &Type) -> String {
        let parts: Vec<_> = t.args.iter().map(type_text).collect();
        let tail = if parts.iter().all(|s| s.bytes().all(|c| c.is_ascii_alphanumeric())) {
            parts.join("_")
        } else {
            parts.iter().map(|s| format!("{}_{s}", s.len())).collect::<Vec<_>>().join("_")
        };
        format!("{}${tail}", t.name)
    }

    impl Templates {
        fn params(&self, key: &str) -> Option<&[TypeParam]> {
            if let Some(d) = self.records.get(key) {
                Some(&d.tparams)
            } else if let Some(d) = self.enums.get(key) {
                Some(&d.tparams)
            } else {
                self.traits.get(key).map(|d| d.tparams.as_slice())
            }
        }
    }

    struct Expand<'a> {
        templates: &'a Templates,
        reqs: &'a mut Requests,
        env: Bindings,
        depth: usize,
        line: usize,
    }

    impl Expand<'_> {
        fn request(&mut self, t: Type, function: bool) -> String {
            let key = if function { type_text(&t) } else { mangled(&t) };
            if self.reqs.seen.contains_key(&key) {
                return key;
            }
            // A nonregular constructor can double the encoded type at every
            // level. Bound its spelling too, before the next substitution.
            if self.depth >= 32 || key.len() > 65536 {
                self.reqs.errors.push(format!(
                    "error[E0108]: expansion of `{}` exceeds 32 levels at line {}",
                    t.name, self.line
                ));
            } else {
                self.reqs.seen.insert(key.clone(), t.clone());
                self.reqs.queue.push_back((t, self.depth + 1, self.line));
            }
            key
        }

        fn ty(&mut self, t: &mut Type) {
            if !self.reqs.errors.is_empty() {
                return;
            }
            if t.args.is_empty() {
                if let Some(actual) = self.env.get(&t.name) {
                    *t = actual.clone();
                    return;
                }
            }
            let constructor = self.templates.params(&t.name).is_some();
            self.depth += usize::from(constructor);
            for a in &mut t.args {
                self.ty(a);
            }
            self.depth -= usize::from(constructor);
            let Some(params) = self.templates.params(&t.name) else {
                return;
            };
            if params.len() != t.args.len() {
                self.reqs.errors.push(format!(
                    "error[E0601]: `{}` takes {} type arguments, found {} at line {}",
                    t.name,
                    params.len(),
                    t.args.len(),
                    self.line
                ));
                return;
            }
            if t.args.iter().any(|a| names_region(a).is_some()) {
                self.reqs.errors.push(format!(
                    "error[E0202]: a region cannot escape in `{}` at line {}",
                    t.name, self.line
                ));
                return;
            }
            let name = self.request(t.clone(), false);
            t.name = name;
            t.args.clear();
        }

        fn name(&mut self, name: &mut String) {
            if !name.contains('[') && !self.env.contains_key(name) {
                return;
            }
            let mut t = head(name);
            self.ty(&mut t);
            *name = type_text(&t);
        }

        fn pat(&mut self, p: &mut Pat) {
            match p {
                Pat::Variant { ty, .. } => self.name(ty),
                Pat::Nest { ty, subs, .. } => {
                    self.name(ty);
                    for sub in subs {
                        self.pat(sub);
                    }
                }
                Pat::Or(subs) => {
                    for sub in subs {
                        self.pat(sub);
                    }
                }
                _ => {}
            }
        }

        fn bounds(&mut self, params: &[TypeParam]) {
            for param in params {
                let Some(ty) = self.env.get(&param.name).cloned() else { continue };
                for mut bound in param.bounds.clone() {
                    self.name(&mut bound);
                    self.reqs.obligations.push((ty.clone(), bound, self.line));
                }
            }
        }

        fn function(&mut self, f: &mut FnDef) {
            self.line = f.line;
            for param in &mut f.params {
                self.ty(&mut param.ty);
            }
            if let Some(ret) = &mut f.ret {
                self.ty(ret);
            }
            for tp in &mut f.tparams {
                for b in &mut tp.bounds {
                    self.name(b);
                }
            }
            walk_block(&mut f.body, self);
        }
    }

    impl Visit for Expand<'_> {
        fn expr(&mut self, e: &mut Expr) {
            self.line = e.line;
            match &mut e.kind {
                ExprKind::Call { name, inst, .. } => {
                    let mut args = inst.borrow().clone();
                    if let Some(ts) = &mut args {
                        for t in ts.iter_mut() {
                            t.source = strip_explicit_marker(t.source.as_deref());
                            self.ty(t);
                        }
                        if let Some(f) = self.templates.functions.get(name) {
                            if f.tparams.len() != ts.len() {
                                self.reqs.errors.push(format!(
                                    "error[E0601]: `{name}` takes {} type arguments at line {}",
                                    f.tparams.len(),
                                    e.line
                                ));
                            } else {
                                *name = self.request(simple_type(name, std::mem::take(ts)), true);
                            }
                            args = None;
                        } else {
                            ts.iter_mut().for_each(mark_explicit_type_arg);
                        }
                    } else if self.templates.functions.contains_key(name) {
                        self.reqs.errors.push(format!(
                            "error[E0601]: supply explicit type arguments for `{name}` at line {}",
                            e.line
                        ));
                    }
                    // Cloned templates must not share inference cells between instances.
                    *inst = inst_site();
                    *inst.borrow_mut() = args;
                }
                ExprKind::Int(_, site) | ExprKind::Binary { ty: site, .. } | ExprKind::Neg(_, site) | ExprKind::BitNot(_, site) => {
                    *site = int_site()
                }
                ExprKind::Method { site, .. } | ExprKind::StaticCall { site, .. } => *site = crate::parser::trait_site(),
                ExprKind::StructLit { name, .. } | ExprKind::Variant { ty: name, .. } | ExprKind::NewIn { ty: name, .. } => {
                    self.name(name)
                }
                ExprKind::Decode { target, .. } => self.ty(target),
                ExprKind::Match { arms, .. } => {
                    for arm in arms {
                        self.pat(&mut arm.pat);
                    }
                }
                ExprKind::Is { pat, .. } => self.pat(pat),
                _ => {}
            }
        }

        fn block(&mut self, b: &mut Block) {
            for s in &mut b.stmts {
                match s {
                    Stmt::Let { ty: Some(t), line, .. } | Stmt::Var { ty: Some(t), line, .. } => {
                        self.line = *line;
                        self.ty(t);
                    }
                    Stmt::LetFields { ty, .. } => self.name(ty),
                    _ => {}
                }
            }
        }
    }

    fn bindings(params: &[TypeParam], args: &[Type]) -> Bindings {
        params.iter().zip(args).map(|(p, a)| (p.name.clone(), a.clone())).collect()
    }

    fn match_type(pattern: &Type, concrete: &Type, params: &[TypeParam], env: &mut Bindings) -> bool {
        if params.iter().any(|p| p.name == pattern.name) && pattern.args.is_empty() {
            if let Some(earlier) = env.get(&pattern.name) {
                return same_shape(earlier, concrete);
            }
            env.insert(pattern.name.clone(), concrete.clone());
            return true;
        }
        pattern.name == concrete.name
            && pattern.args.len() == concrete.args.len()
            && pattern.args.iter().zip(&concrete.args).all(|(a, b)| match_type(a, b, params, env))
    }

    fn instantiate_impl(im: &TraitImpl, methods: &[FnDef], concrete: &Type, program: &mut Program, pass: &mut Expand<'_>) {
        pass.env.clear();
        if !match_type(&im.for_ty, concrete, &im.tparams, &mut pass.env) {
            return;
        }
        pass.bounds(&im.tparams);
        let mut instance = im.clone();
        let mut tr = simple_type(&im.trait_name, im.trait_args.clone());
        pass.ty(&mut tr);
        instance.trait_name = tr.name;
        instance.trait_args.clear();
        instance.tparams.clear();
        instance.for_ty = concrete.clone();
        pass.ty(&mut instance.for_ty);
        instance.type_name = instance.for_ty.name.clone();
        pass.env.insert(im.type_name.clone(), instance.for_ty.clone());
        for (method, original) in instance.methods.iter().zip(methods) {
            let mut f = original.clone();
            f.name = format!("{}::{method}[{}]", instance.trait_name, instance.type_name);
            pass.function(&mut f);
            program.fns.push(f);
        }
        program.trait_impls.push(instance);
    }

    fn refers(t: &Type, data: &Templates) -> bool {
        data.params(&t.name).is_some() || t.args.iter().any(|arg| refers(arg, data))
    }

    // A type parameter may appear only in a local annotation or constructor.
    // Include transitive calls between these functions even if the outer
    // signature itself does not mention a type constructor.
    fn needs_specialization(f: &mut FnDef, data: &Templates) -> bool {
        struct Uses<'a>(&'a Templates, bool);
        impl Visit for Uses<'_> {
            fn expr(&mut self, e: &mut Expr) {
                self.1 |= match &e.kind {
                    ExprKind::Call { name, inst, .. } => {
                        self.0.functions.contains_key(name) || inst.borrow().iter().flatten().any(|ty| refers(ty, self.0))
                    }
                    ExprKind::StructLit { name, .. } | ExprKind::Variant { ty: name, .. } | ExprKind::NewIn { ty: name, .. } => {
                        name.split_once('[').is_some_and(|(n, _)| self.0.params(n).is_some())
                    }
                    ExprKind::Decode { target, .. } => refers(target, self.0),
                    _ => false,
                };
            }
            fn block(&mut self, b: &mut Block) {
                self.1 |= b.stmts.iter().any(|s| match s {
                    Stmt::Let { ty: Some(ty), .. } | Stmt::Var { ty: Some(ty), .. } => refers(ty, self.0),
                    Stmt::LetFields { ty, .. } => ty.split_once('[').is_some_and(|(n, _)| self.0.params(n).is_some()),
                    _ => false,
                });
            }
        }
        if f.params.iter().any(|param| refers(&param.ty, data)) || f.ret.as_ref().is_some_and(|r| refers(r, data)) {
            return true;
        }
        let mut uses = Uses(data, false);
        walk_block(&mut f.body, &mut uses);
        uses.1
    }

    // Check overlap at declaration time, including pairs that have no call sites.
    // Rename the two parameter sets apart, then unify the trait and receiver
    // together. Repeated variables must agree and cannot contain themselves.
    fn overlap(a: &TraitImpl, b: &TraitImpl) -> bool {
        if a.trait_name != b.trait_name || a.trait_args.len() != b.trait_args.len() {
            return false;
        }
        fn terms(i: &TraitImpl, side: char) -> Vec<Type> {
            let vars = i
                .tparams
                .iter()
                .map(|p| (p.name.clone(), simple_type(&format!("#{side}{}", p.name), vec![])))
                .collect();
            let mut ts = i.trait_args.clone();
            let mut recv = i.for_ty.clone();
            recv.name = i.type_name.clone();
            ts.push(recv);
            ts.iter().map(|t| subst_type(t, &vars)).collect()
        }
        fn deref<'a>(mut t: &'a Type, env: &'a Bindings) -> &'a Type {
            while let Some(next) = env.get(&t.name) {
                t = next;
            }
            t
        }
        fn occurs(var: &str, t: &Type, env: &Bindings) -> bool {
            let t = deref(t, env);
            t.name == var || t.args.iter().any(|a| occurs(var, a, env))
        }
        let mut env = Bindings::new();
        let mut pairs: Vec<_> = terms(a, 'a').into_iter().zip(terms(b, 'b')).collect();
        while let Some((l, r)) = pairs.pop() {
            let (l, r) = (deref(&l, &env), deref(&r, &env));
            if l.name == r.name && l.args.len() == r.args.len() {
                pairs.extend(l.args.iter().cloned().zip(r.args.iter().cloned()));
            } else {
                let (v, t) = if l.name.starts_with('#') { (l, r) } else { (r, l) };
                if !v.name.starts_with('#') || occurs(&v.name, t, &env) {
                    return false;
                }
                env.insert(v.name.clone(), t.clone());
            }
        }
        true
    }

    fn validate_declarations(p: &Program) -> Vec<String> {
        let mut errors = Vec::new();
        for (i, im) in p.trait_impls.iter().enumerate() {
            if p.trait_impls[..i].iter().any(|other| overlap(other, im)) {
                errors.push(format!(
                    "error[E0603]: overlapping impls of `{}` for `{}` (R-TRT-3) at line {}",
                    im.trait_name, im.type_name, im.line
                ));
            }
        }
        let mut names = HashSet::new();
        for (key, params, line) in p
            .structs
            .iter()
            .map(|d| (&d.name, &d.tparams, d.line))
            .chain(p.enums.iter().map(|d| (&d.name, &d.tparams, d.line)))
            .chain(p.traits.iter().map(|d| (&d.name, &d.tparams, d.line)))
        {
            if !names.insert(key) && !params.is_empty() {
                errors.push(format!("error[E1402]: duplicate type `{key}` at line {line}"));
            }
            let mut vars = HashSet::new();
            for tp in params {
                if !vars.insert(&tp.name) {
                    errors.push(format!("error[E0601]: duplicate type parameter `{}` at line {line}", tp.name));
                }
            }
        }
        let is_error = |name: &str| p.impls.iter().any(|e| e.type_name == name)
            || crate::types::builtin_error_meta().iter().any(|(builtin,_)| *builtin == name);
        let mut check_fields = |params:&[TypeParam], fields:Vec<&Type>, line:usize| {
            let mut pending=fields;
            while let Some(t)=pending.pop() {
                if !names.contains(&t.name) && !params.iter().any(|p|p.name==t.name)
                    && !crate::types::template_type_name(&t.name) && !is_error(&t.name) {
                    errors.push(format!("error[E1402]: unknown type `{}` in generic declaration at line {line}", t.name));
                }
                pending.extend(&t.args);
            }
        };
        for s in p.structs.iter().filter(|s| !s.tparams.is_empty()) {
            check_fields(&s.tparams,s.fields.iter().map(|(_,t)|t).collect(),s.line);
        }
        for e in p.enums.iter().filter(|e| !e.tparams.is_empty()) {
            check_fields(&e.tparams,e.variants.iter().flat_map(|(_,ts)|ts).collect(),e.line);
        }
        for s in p.structs.iter().filter(|s| s.resource && !s.tparams.is_empty()) {
            if let Some(name)=s.closes.as_deref().filter(|n| !is_error(n) && !s.tparams.iter().any(|p| p.name==*n)) {
                errors.push(format!("error[E0501]: close error `{name}` does not implement Error at line {}",s.line));
            }
            if s.unwind.is_none() {
                errors.push(format!(
                    "error[E0805]: resource type `{}` needs on_unwind(self) at line {}",
                    s.name, s.line
                ));
            }
        }
        errors
    }
    pub(super) fn expand(p: &mut Program) -> Result<(), Vec<String>> {
        if !p.structs.iter().any(|s| !s.tparams.is_empty())
            && !p.enums.iter().any(|s| !s.tparams.is_empty())
            && !p.traits.iter().any(|t| !t.tparams.is_empty())
            && !p
                .trait_impls
                .iter()
                .any(|i| !i.tparams.is_empty() || !i.trait_args.is_empty() || !i.for_ty.args.is_empty())
        {
            return Ok(());
        }
        // Generic bodies can disappear before a concrete instance is requested.
        // Enforce their direct purity promises even when no instance is needed.
        if let Some(e) = crate::checker::template_purity_error(p) {return Err(vec![e]);}
        let errors = validate_declarations(p);
        if !errors.is_empty() {
            return Err(errors);
        }
        let mut data = Templates::default();
        let mut reqs = Requests::default();
        for s in std::mem::take(&mut p.structs) {
            if s.tparams.is_empty() {
                p.structs.push(s);
                continue;
            }
            if let Some(u) = &s.unwind {
                if let Some(i) = p.fns.iter().position(|f| f.name == u.fn_name) {
                    data.unwinds.insert(s.name.clone(), p.fns.remove(i));
                }
            }
            data.records.insert(s.name.clone(), s);
        }
        for s in std::mem::take(&mut p.enums) {
            if s.tparams.is_empty() {
                p.enums.push(s);
                continue;
            }
            data.enums.insert(s.name.clone(), s);
        }
        for s in std::mem::take(&mut p.traits) {
            if s.tparams.is_empty() {
                p.traits.push(s);
                continue;
            }
            data.traits.insert(s.name.clone(), s);
        }
        for mut im in std::mem::take(&mut p.trait_impls) {
            if im.tparams.is_empty() && im.trait_args.is_empty() && im.for_ty.args.is_empty() {
                p.trait_impls.push(im);
                continue;
            }
            im.for_ty.name = im.type_name.clone();
            let mut methods = Vec::new();
            for m in &im.methods {
                let full = format!("{}::{m}[{}]", im.trait_name, im.type_name);
                if let Some(i) = p.fns.iter().position(|f| f.name == full) {
                    methods.push(p.fns.remove(i));
                }
            }
            data.impls.push((im, methods));
        }
        loop {
            let before = data.functions.len();
            for mut f in std::mem::take(&mut p.fns) {
                if !f.tparams.is_empty() && needs_specialization(&mut f, &data) {
                    data.functions.insert(f.name.clone(), f);
                } else {
                    p.fns.push(f);
                }
            }
            if data.functions.len() == before {
                break;
            }
        }
        let mut pass = Expand {
            templates: &data,
            reqs: &mut reqs,
            env: Bindings::new(),
            depth: 0,
            line: 0,
        };
        for s in &mut p.structs {
            pass.line = s.line;
            for (_, t) in &mut s.fields {
                pass.ty(t);
            }
        }
        for s in &mut p.enums {
            pass.line = s.line;
            for (_, ts) in &mut s.variants {
                for t in ts {
                    pass.ty(t);
                }
            }
        }
        for tr in &mut p.traits {
            for f in &mut tr.methods {
                pass.function(f);
            }
        }
        for f in &mut p.fns {
            pass.function(f);
        }
        for t in &mut p.tests {
            walk_block(&mut t.body, &mut pass);
        }
        for reg in &mut p.registries {
            pass.line = reg.line;
            for t in &mut reg.params {
                pass.ty(t);
            }
            pass.ty(&mut reg.ret);
        }
        for (im, methods) in &data.impls {
            if im.tparams.is_empty() {
                instantiate_impl(im, methods, &im.for_ty, p, &mut pass);
            }
        }
        while let Some((t, depth, line)) = pass.reqs.queue.pop_front() {
            if !pass.reqs.errors.is_empty() {
                break;
            }
            pass.depth = depth;
            pass.line = line;
            if let Some(template) = data.functions.get(&t.name) {
                let mut f = template.clone();
                f.name = type_text(&t);
                f.tparams.clear();
                pass.env = bindings(&template.tparams, &t.args);
                pass.bounds(&template.tparams);
                pass.function(&mut f);
                // A normal close on a library lease must recycle its item just
                // as cancellation does. Only the declaring package owns this hook.
                if f.pkg == "wire" && t.name == "lease_close" && f.params.len() == 1 {
                    let mut receiver = &f.params[0].ty;
                    if matches!(receiver.name.as_str(), "unique" | "own") && receiver.args.len()==1 {
                        receiver=&receiver.args[0];
                    }
                    if receiver.name.starts_with("Lease$") {
                        let mut closer=f.clone();
                        closer.name=format!("wire$close${}",receiver.name);
                        closer.is_pub=false;
                        p.fns.push(closer);
                    }
                }
                p.fns.push(f);
                continue;
            }
            let name = mangled(&t);
            let params = data.params(&t.name).unwrap();
            pass.env = bindings(params, &t.args);
            pass.bounds(params);
            if let Some(template) = data.records.get(&t.name) {
                let mut s = template.clone();
                s.tparams.clear();
                s.name = name.clone();
                for (_, ty) in &mut s.fields {
                    pass.ty(ty);
                }
                if let (Some(u), Some(original)) = (&mut s.unwind, data.unwinds.get(&t.name)) {
                    let mut f = original.clone();
                    u.fn_name = format!("on_unwind[{name}]");
                    f.name = u.fn_name.clone();
                    pass.env.insert(t.name.clone(), simple_type(&name, vec![]));
                    pass.function(&mut f);
                    p.fns.push(f);
                }
                p.structs.push(s);
            } else if let Some(template) = data.enums.get(&t.name) {
                let mut s = template.clone();
                s.tparams.clear();
                s.name = name;
                for (_, ts) in &mut s.variants {
                    for ty in ts {
                        pass.ty(ty);
                    }
                }
                p.enums.push(s);
            } else if let Some(template) = data.traits.get(&t.name) {
                let mut s = template.clone();
                s.tparams.clear();
                s.name = name;
                for f in &mut s.methods {
                    pass.function(f);
                }
                p.traits.push(s);
            }
            for (im, methods) in &data.impls {
                if !im.tparams.is_empty() && im.type_name == t.name {
                    instantiate_impl(im, methods, &t, p, &mut pass);
                }
            }
        }
        if reqs.errors.is_empty() {
            crate::types::check_data_bounds(p, &reqs.obligations)
        } else {
            Err(reqs.errors)
        }
    }
}

pub(crate) fn specialize_data(prog: &mut Program) -> Result<(), Vec<String>> {
    data::expand(prog)
}
