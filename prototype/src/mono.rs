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

use crate::parser::{inst_site, int_site, Arm, Block, EnumDef, Expr, ExprKind, FnDef, Lit, Param, Pat, Program, Stmt, Type};
use crate::testlower::{walk_block, Visit};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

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
fn lower_type(t: &Type) -> Type {
    if t.name == "dyn" && t.args.len() == 1 {
        return Type { name: dyn_enum(&t.args[0].name), args: Vec::new(), source: None, region: None };
    }
    Type { name: t.name.clone(), args: t.args.iter().map(lower_type).collect(), source: t.source.clone(), region: t.region.clone() }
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

/// The coercion sites of the program (R-TRT-9): a `let` or `var` with a `dyn` type, a `return` or tail of a function
/// with a `dyn` result, and an argument of a function whose parameter is a `dyn`. The checker then types each one.
pub fn insert_coercions(prog: &mut Program) {
    struct Sites {
        params: HashMap<String, Vec<Type>>,
        ret: Option<Type>,
    }
    impl Visit for Sites {
        fn expr(&mut self, e: &mut Expr) {
            if let ExprKind::Call { name, args, .. } = &mut e.kind {
                if name == "dyn" {
                    return;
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
    let mut sites = Sites { params, ret: None };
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
}

/// Lowers the `dyn` forms of the program (lane 035 S3): one enum `Trait$dyn` per sealed trait with its implementors as
/// variants, each coercion call becomes its variant constructor (or the value itself, for the identity), each method
/// call on a `dyn` becomes a match whose arm calls `Trait::m[Type]`, and every `dyn` type becomes the enum.
fn lower_dyn(prog: &mut Program) {
    let sealed: Vec<String> = prog.traits.iter().filter(|t| t.sealed).map(|t| t.name.clone()).collect();
    if sealed.is_empty() {
        return;
    }
    // An enum that has the name of a sealed trait makes `Shape::Sq(..)` ambiguous: its arms stay as the user wrote them (as on the base).
    let shadowed: HashSet<String> = prog.enums.iter().map(|e| e.name.clone()).filter(|n| sealed.contains(n)).collect();
    let mut impls: HashMap<String, Vec<String>> = HashMap::new();
    for s in &sealed {
        let list: Vec<String> = prog.trait_impls.iter().filter(|ti| &ti.trait_name == s).map(|ti| ti.type_name.clone()).collect();
        if !list.is_empty() {
            prog.enums.push(EnumDef {
                name: dyn_enum(s),
                unique: false,
                variants: list.iter().map(|t| (t.clone(), vec![Type { name: t.clone(), args: Vec::new(), source: None, region: None }])).collect(),
                line: 0,
            });
        }
        impls.insert(s.clone(), list);
    }
    struct Lower {
        impls: HashMap<String, Vec<String>>,
        shadowed: HashSet<String>,
        next: usize,
    }
    impl Lower {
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
    impl Visit for Lower {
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
                    if implementor.is_empty() {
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
                    *t = lower_type(t);
                }
            }
        }
    }
    for f in prog.fns.iter_mut() {
        for p in f.params.iter_mut() {
            p.ty = lower_type(&p.ty);
        }
        f.ret = f.ret.as_ref().map(lower_type);
        walk_block(&mut f.body, &mut Lower { impls: impls.clone(), shadowed: shadowed.clone(), next: 0 });
    }
    for t in prog.tests.iter_mut() {
        walk_block(&mut t.body, &mut Lower { impls: impls.clone(), shadowed: shadowed.clone(), next: 0 });
    }
    // lane 129 (B-649): the trait's own method signatures too, so the instance recheck compares an impl (lowered above) with them.
    for tr in prog.traits.iter_mut() {
        for m in tr.methods.iter_mut() {
            for p in m.params.iter_mut() {
                p.ty = lower_type(&p.ty);
            }
            m.ret = m.ret.as_ref().map(lower_type);
        }
    }
    for s in prog.structs.iter_mut() {
        for (_, t) in s.fields.iter_mut() {
            *t = lower_type(t);
        }
    }
    for e in prog.enums.iter_mut() {
        for (_, payload) in e.variants.iter_mut() {
            for t in payload.iter_mut() {
                *t = lower_type(t);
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
fn instance_name(generic: &str, targs: &[Type]) -> String {
    let parts: Vec<String> = targs.iter().map(type_text).collect();
    format!("{}[{}]", generic, parts.join(","))
}

/// A type as written in an instance name.
fn type_text(t: &Type) -> String {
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

/// The instances a body asks for: (generic name, its type arguments), and the rewriting of one body under `env`.
struct Rewrite<'a> {
    env: &'a HashMap<String, Type>,
    requests: Vec<(String, Vec<Type>)>,
}

impl Visit for Rewrite<'_> {
    fn expr(&mut self, e: &mut Expr) {
        // A bound method of a type parameter (`Ord::le[T]`) names its impl in the instance (`Ord::le[Int]`). A static call
        // `T::m(args)` (lane 283) is the same with no receiver.
        let resolve_site = |site: &crate::parser::TraitSite, env: &HashMap<String, Type>| {
            let target = site.borrow().clone()?;
            Some(match target.rsplit_once('[') {
                Some((head, p)) => match env.get(p.trim_end_matches(']')) {
                    Some(c) => format!("{}[{}]", head, c.name),
                    None => target.clone(),
                },
                None => target.clone(),
            })
        };
        match &e.kind {
            ExprKind::Method { site, .. } => {
                if let Some(resolved) = resolve_site(site, self.env) {
                    if let ExprKind::Method { recv, args, .. } = std::mem::replace(&mut e.kind, ExprKind::Bool(false)) {
                        let mut all = vec![*recv];
                        all.extend(args);
                        e.kind = ExprKind::Call { name: resolved, args: all, inst: inst_site() };
                    }
                }
            }
            ExprKind::StaticCall { site, .. } => {
                if let Some(resolved) = resolve_site(site, self.env) {
                    if let ExprKind::StaticCall { args, .. } = std::mem::replace(&mut e.kind, ExprKind::Bool(false)) {
                        e.kind = ExprKind::Call { name: resolved, args, inst: inst_site() };
                    }
                }
            }
            _ => {}
        }
        match &mut e.kind {
            // Direct `convert(x)` lowers to the resolved `convert[From,To]` function (B-1478).
            ExprKind::Call { name, inst, .. } if name == "convert" => {
                let target = inst.borrow().as_ref().and_then(|v| v.first()).map(|t| t.name.clone());
                if let Some(target) = target {
                    *name = target;
                    *inst.borrow_mut() = None;
                }
            }
            // A call of a generic function is a call of its instance; the site's arguments are read under `env`.
            ExprKind::Call { name, inst, .. } => {
                let targs = inst.borrow().clone();
                if let Some(targs) = targs {
                    let concrete: Vec<Type> = targs.iter().map(|t| subst_type(t, self.env)).collect();
                    self.requests.push((name.clone(), concrete.clone()));
                    *name = instance_name(name, &concrete);
                }
            }
            ExprKind::Decode { target, .. } => *target = subst_type(target, self.env),
            _ => {}
        }
    }

    fn block(&mut self, b: &mut Block) {
        if self.env.is_empty() {
            return;
        }
        for s in b.stmts.iter_mut() {
            match s {
                Stmt::Let { ty: Some(t), .. } | Stmt::Var { ty: Some(t), .. } => *t = subst_type(t, self.env),
                _ => {}
            }
        }
    }
}

/// Rewrites a body under `env` and returns the instances it asks for.
fn rewrite_body(b: &mut Block, env: &HashMap<String, Type>) -> Vec<(String, Vec<Type>)> {
    let mut r = Rewrite { env, requests: Vec::new() };
    walk_block(b, &mut r);
    r.requests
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

/// Monomorphizes the program in place: non-generic functions and tests are rewritten, each needed instance of a generic
/// function is added, and the generic functions are removed. Returns the instance counts for `--emit-mono-stats`.
pub fn monomorphize(prog: &mut Program) -> MonoStats {
    lower_dyn(prog);
    let empty = HashMap::new();
    let generic: HashMap<String, FnDef> = prog.fns.iter().filter(|f| !f.tparams.is_empty()).map(|f| (f.name.clone(), f.clone())).collect();
    let generic_order: Vec<String> = prog.fns.iter().filter(|f| !f.tparams.is_empty()).map(|f| f.name.clone()).collect();

    // instance name -> (generic name, type arguments), and the instances still to be made.
    let mut instances: BTreeMap<String, (String, Vec<Type>)> = BTreeMap::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    let mut fns: Vec<FnDef> = Vec::new();
    for mut f in std::mem::take(&mut prog.fns) {
        if !f.tparams.is_empty() {
            continue;
        }
        let reqs = rewrite_body(&mut f.body, &empty);
        ask(reqs, &mut instances, &mut queue);
        fns.push(f);
    }
    for t in prog.tests.iter_mut() {
        let reqs = rewrite_body(&mut t.body, &empty);
        ask(reqs, &mut instances, &mut queue);
    }

    while let Some(iname) = queue.pop_front() {
        let (gname, targs) = instances[&iname].clone();
        let g = &generic[&gname];
        let env: HashMap<String, Type> = g.tparams.iter().map(|t| t.name.clone()).zip(targs.iter().cloned()).collect();
        let mut f = g.clone();
        f.name = iname;
        f.tparams = Vec::new();
        for p in f.params.iter_mut() {
            p.ty = subst_type(&p.ty, &env);
        }
        f.ret = f.ret.as_ref().map(|t| subst_type(t, &env));
        let reqs = rewrite_body(&mut f.body, &env);
        ask(reqs, &mut instances, &mut queue);
        fns.push(f);
    }
    prog.fns = fns;

    let mut generics = Vec::new();
    for g in generic_order {
        let n = instances.values().filter(|(name, _)| *name == g).count();
        generics.push((g, n));
    }
    MonoStats { generics, total: instances.len() }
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
