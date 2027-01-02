//! Resolve composition roots before ordinary ownership and effect checking.
//! A plan contains direct calls in dependency order. No name lookup survives lowering.
use crate::parser::*;
use std::collections::{BTreeMap as Map, BTreeSet as Set};

fn err(code: &str, line: usize, msg: impl std::fmt::Display) -> String {
    format!("error[{code}]: {msg} at line {line}")
}

fn arg<'a>(a: &'a Attr, key: &str) -> Option<&'a AttrVal> {
    a.args
        .iter()
        .find(|x| x.key.as_deref() == Some(key))
        .map(|x| &x.value)
}

fn path(a: &Attr, key: &str) -> Option<String> {
    match arg(a, key)? {
        AttrVal::Path(p) if p.len() == 1 => Some(p[0].clone()),
        _ => None,
    }
}

fn schema(f: &FnDef, a: &Attr) -> Result<(), String> {
    let bad = |key: &str| {
        err(
            "E0707",
            a.line,
            format!(
                "invalid or repeated `{key}` in `@{}` on `{}`",
                a.name, f.name
            ),
        )
    };
    let mut seen = Set::new();
    for x in &a.args {
        let k = x.key.as_deref().ok_or_else(|| bad("unnamed argument"))?;
        if !seen.insert(k) {
            return Err(bad(k));
        }
        match (a.name.as_str(), k, &x.value) {
            ("wire", "lifetime", AttrVal::Lit(Lit::Str(v)))
                if matches!(v.as_str(), "app" | "scoped" | "pooled" | "transient") =>
            {
                ()
            }
            ("wire", "lazy", AttrVal::Lit(Lit::Bool(_))) => (),
            ("wire", "bind", _)
            | ("wire_root", "app_scope" | "req_scope", _)
            | ("wire_test", "base", _)
                if path(a, k).is_some() =>
            {
                ()
            }
            ("wire_root", "providers", AttrVal::Providers(v))
                if v.iter().all(|(_, x)| x.is_none()) =>
            {
                ()
            }
            ("wire_test", "replace", AttrVal::Providers(v))
                if v.iter().all(|(_, x)| x.is_some()) =>
            {
                ()
            }
            _ => return Err(bad(k)),
        }
    }
    let required: &[&str] = match a.name.as_str() {
        "wire" => &["lifetime"],
        "wire_root" => &["providers"],
        _ => &["base", "replace"],
    };
    for k in required {
        if !seen.contains(k) {
            return Err(bad(k));
        }
    }
    if f.foreign_attr().is_some()
        || !f.tparams.is_empty()
        || f.ret.is_none()
        || f.bodyless != (a.name != "wire")
    {
        return Err(err("E0707",f.line,"use a concrete provider with a return type and body, or a root signature ending in `;`"));
    }
    Ok(())
}

fn bare(mut t: &Type) -> &Type {
    while matches!(t.name.as_str(), "var" | "unique" | "borrow" | "own") && t.args.len() == 1 {
        t = &t.args[0];
    }
    t
}
fn output(f: &FnDef) -> &Type {
    let t = f.ret.as_ref().expect("validated provider");
    if t.name == "Result" && t.args.len() == 2 {
        &t.args[1]
    } else {
        t
    }
}
fn key(t: &Type) -> String {
    let t = bare(t);
    if t.name == "Lazy" && t.args.len() == 2 {
        return key(&t.args[1]);
    }
    if t.args.is_empty() {
        return t.name.clone();
    }
    format!(
        "{}[{}]",
        t.name,
        t.args.iter().map(key).collect::<Vec<_>>().join(",")
    )
}

#[derive(Debug, Clone)]
pub(crate) struct Row {
    pub root: String,
    pub provider: String,
    pub lifetime: String,
    pub lazy: bool,
    pub bind: Option<String>,
    pub dependencies: Vec<String>,
    pub line: usize,
}
#[derive(Debug, Clone)]
struct Node<'a> {
    f: &'a FnDef,
    life: &'a str,
    lazy: bool,
    bind: Option<String>,
}
impl Node<'_> {
    fn key(&self) -> String {
        self.bind
            .as_ref()
            .map_or_else(|| key(output(self.f)), |tr| format!("dyn[{tr}]"))
    }
}
struct Plan<'a> {
    root: &'a FnDef,
    app: String,
    req: String,
    nodes: Vec<Node<'a>>,
    edges: Vec<Vec<usize>>,
    order: Vec<usize>,
    inputs: Map<String, String>,
    targets: Vec<usize>,
}
impl Plan<'_> {
    fn rows(&self) -> Vec<Row> {
        self.order
            .iter()
            .map(|&i| {
                let n = &self.nodes[i];
                Row {
                    root: self.root.name.clone(),
                    provider: n.f.name.clone(),
                    lifetime: n.life.into(),
                    lazy: n.lazy,
                    bind: n.bind.clone(),
                    dependencies: self.edges[i]
                        .iter()
                        .map(|&d| self.nodes[d].f.name.clone())
                        .collect(),
                    line: n.f.line,
                }
            })
            .collect()
    }
}

// Tarjan's active stack specialized for DAGs. A back edge already proves a
// nontrivial component (or a self-loop), so report the exact path immediately.
// Iterative frames keep adversarial dependency chains off the compiler stack.
fn order(nodes: &[Node<'_>], edges: &[Vec<usize>], starts: &[usize]) -> Result<Vec<usize>, String> {
    let mut state = vec![0; nodes.len()];
    let mut sorted = vec![];
    let mut stack = vec![];
    for &start in starts {
        if state[start] != 0 {
            continue;
        }
        stack.push((start, 0));
        state[start] = 1;
        while let Some(&mut (i, ref mut next)) = stack.last_mut() {
            if let Some(&d) = edges[i].get(*next) {
                *next += 1;
                match state[d] {
                    0 => {
                        state[d] = 1;
                        stack.push((d, 0));
                    }
                    1 => {
                        let chain = stack
                            .iter()
                            .skip_while(|(k, _)| *k != d)
                            .map(|(k, _)| nodes[*k].f.name.as_str())
                            .chain([nodes[d].f.name.as_str()])
                            .collect::<Vec<_>>()
                            .join(" -> ");
                        return Err(err(
                            "E1503",
                            nodes[i].f.line,
                            format!("dependency cycle: {chain}"),
                        ));
                    }
                    _ => (),
                }
            } else {
                state[i] = 2;
                sorted.push(i);
                stack.pop();
            }
        }
    }
    Ok(sorted)
}

fn plans<'a>(functions: impl Iterator<Item = &'a FnDef>) -> Result<Vec<Plan<'a>>, String> {
    let mut providers = Map::new();
    let mut roots = Map::new();
    let mut tests = vec![];
    for f in functions {
        let mut attrs = f
            .attrs
            .iter()
            .filter(|a| matches!(a.name.as_str(), "wire" | "wire_root" | "wire_test"));
        let Some(a) = attrs.next() else { continue };
        if attrs.next().is_some() {
            return Err(err(
                "E0707",
                a.line,
                "only one wiring attribute is allowed per function",
            ));
        }
        schema(f, a)?;
        match a.name.as_str() {
            "wire" => {
                let Some(AttrVal::Lit(Lit::Str(life))) = arg(a, "lifetime") else {
                    unreachable!()
                };
                let lazy = matches!(arg(a, "lazy"), Some(AttrVal::Lit(Lit::Bool(true))));
                providers.insert(
                    f.name.as_str(),
                    Node {
                        f,
                        life,
                        lazy,
                        bind: path(a, "bind"),
                    },
                );
            }
            "wire_root" => {
                roots.insert(f.name.as_str(), (f, a));
            }
            _ => tests.push((f, a)),
        }
    }
    let mut result = vec![];
    for (root, attr) in roots.values().copied().chain(tests) {
        let base = if attr.name == "wire_test" {
            let name = path(attr, "base").unwrap();
            roots
                .get(name.as_str())
                .ok_or_else(|| err("E0601", root.line, format!("unknown wiring root `{name}`")))?
                .1
        } else {
            attr
        };
        let app = path(base, "app_scope").unwrap_or_else(|| "AppScope".into());
        let req = path(base, "req_scope").unwrap_or_else(|| "ReqScope".into());
        let find = |name: &str| {
            providers.get(name).cloned().ok_or_else(|| {
                err(
                    "E0601",
                    root.line,
                    format!("missing @wire provider `{name}`"),
                )
            })
        };
        let Some(AttrVal::Providers(items)) = arg(base, "providers") else {
            unreachable!()
        };
        let mut nodes = items
            .iter()
            .map(|(name, _)| find(name))
            .collect::<Result<Vec<_>, _>>()?;
        let mut slots = Map::new();
        for (i, n) in nodes.iter().enumerate() {
            if let Some(prev) = slots.insert(n.key(), i) {
                let other = nodes[prev].f;
                return Err(err(
                    "E1402",
                    n.f.line,
                    format!(
                        "duplicate providers for {}: `{}` (line {}) and `{}`",
                        n.key(),
                        other.name,
                        other.line,
                        n.f.name
                    ),
                ));
            }
        }
        let mut inputs = Map::new();
        for p in &root.params {
            let k = key(&p.ty);
            if inputs.insert(k.clone(), p.name.clone()).is_some() || slots.contains_key(&k) {
                return Err(err(
                    "E1402",
                    root.line,
                    format!("ambiguous root input `{k}`"),
                ));
            }
        }
        // Keep the original consumers as entry points. Replacing a port must
        // not turn the now unused database or pool into another entry point.
        let used: Set<_> = nodes
            .iter()
            .flat_map(|n| n.f.params.iter().map(|p| key(&p.ty)))
            .collect();
        let targets = if let Some(&i) = slots.get(&key(output(root))) {
            vec![i]
        } else {
            nodes
                .iter()
                .enumerate()
                .filter(|(_, n)| !used.contains(&n.key()))
                .map(|(i, _)| i)
                .collect()
        };
        if let Some(AttrVal::Providers(replacements)) = arg(attr, "replace") {
            let mut seen = Set::new();
            for (port, target) in replacements {
                if !seen.insert(port) {
                    return Err(err(
                        "E1402",
                        attr.line,
                        format!("repeated replacement for `{port}`"),
                    ));
                }
                let k = format!("dyn[{port}]");
                let &slot = slots
                    .get(&k)
                    .ok_or_else(|| err("E0601", attr.line, format!("unknown port `{port}`")))?;
                let mut replacement = find(target.as_deref().unwrap())?;
                if replacement.bind.as_ref().is_some_and(|b| b != port) {
                    return Err(err("E0601", attr.line, "replacement binds another port"));
                }
                replacement.bind = Some(port.clone());
                nodes[slot] = replacement;
            }
        }
        let mut edges = vec![vec![]; nodes.len()];
        let mut missing = Map::new();
        for (i, n) in nodes.iter().enumerate() {
            for p in &n.f.params {
                let k = key(&p.ty);
                if let Some(&d) = slots.get(&k) {
                    edges[i].push(d);
                } else if !inputs.contains_key(&k) {
                    missing.insert(
                        i,
                        err(
                            "E0601",
                            n.f.line,
                            format!(
                                "missing provider for `{}({}: {})` in `{}`",
                                n.f.name, p.name, k, root.name
                            ),
                        ),
                    );
                }
            }
        }
        let starts = if attr.name == "wire_root" {
            (0..nodes.len()).collect()
        } else {
            targets.clone()
        };
        let sorted = order(&nodes, &edges, &starts)?;
        let mut capture = vec![None; nodes.len()];
        for &i in &sorted {
            if let Some(e) = missing.remove(&i) {
                return Err(e);
            }
            let n = &nodes[i];
            if let Some(&child) = edges[i].iter().find(|&&d| capture[d].is_some()) {
                if n.life == "app" {
                    let mut chain = vec![n.f.name.as_str()];
                    let mut j = child;
                    loop {
                        chain.push(&nodes[j].f.name);
                        if nodes[j].life != "transient" {
                            break;
                        }
                        j = capture[j].unwrap();
                    }
                    return Err(err("E0202",n.f.line,format!("captive dependency (app outlives {}): {}\nhelp: use a scoped provider or inject an app pool",nodes[j].life,chain.join(" -> "))));
                }
                capture[i] = Some(child);
            }
            if matches!(n.life, "scoped" | "pooled") {
                capture[i] = Some(i);
            }
        }
        // A lazy application provider with no consumer is never awakened.
        let sorted = if bare(output(root)).name == app {
            let starts: Vec<_> = sorted
                .iter()
                .copied()
                .filter(|&i| nodes[i].life != "app" || !nodes[i].lazy)
                .collect();
            order(&nodes, &edges, &starts)?
        } else {
            sorted
        };
        result.push(Plan {
            root,
            app,
            req,
            nodes,
            edges,
            order: sorted,
            inputs,
            targets,
        });
    }
    Ok(result)
}

pub(crate) fn evidence<'a>(fns: impl Iterator<Item = &'a FnDef>) -> Result<Vec<Row>, String> {
    Ok(plans(fns)?.iter().flat_map(Plan::rows).collect())
}

fn ty(name: &str, args: Vec<Type>) -> Type {
    Type {
        name: name.into(),
        args,
        source: None,
        region: None,
    }
}
fn value(name: &str, line: usize) -> Expr {
    Expr {
        line,
        kind: ExprKind::Var(name.into()),
    }
}
fn call(name: &str, args: Vec<Expr>, line: usize) -> Expr {
    Expr {
        line,
        kind: ExprKind::Call {
            name: name.into(),
            args,
            inst: inst_site(),
        },
    }
}
fn field(base: &str, name: &str, line: usize) -> Expr {
    Expr {
        line,
        kind: ExprKind::Field {
            base: Box::new(value(base, line)),
            name: name.into(),
        },
    }
}
fn let_stmt(name: &str, v: Expr) -> Stmt {
    Stmt::Let {
        name: name.into(),
        line: v.line,
        ty: None,
        value: v,
    }
}
fn slot(i: usize) -> String {
    format!("__wire_slot_{i}")
}
fn empty() -> Block {
    Block {
        stmts: vec![],
        tail: None,
    }
}
fn close(name: &str, t: &Type, line: usize) -> Stmt {
    let x = value(name, line);
    Stmt::Discard(match bare(t).name.as_str() {
        n @ ("Lease" | "Pool") if bare(t).args.len() == 1 => {
            let mut types = bare(t).args.clone();
            types.iter_mut().for_each(mark_explicit_type_arg);
            let inst = inst_site();
            *inst.borrow_mut() = Some(types);
            Expr {
                line,
                kind: ExprKind::Call {
                    name: if n == "Lease" {
                        "lease_close".into()
                    } else {
                        "pool_close".into()
                    },
                    args: vec![x],
                    inst,
                },
            }
        }
        _ => Expr {
            line,
            kind: ExprKind::Method {
                recv: Box::new(x),
                name: "close".into(),
                args: vec![],
                site: trait_site(),
            },
        },
    })
}

fn unwrap_result(v: Expr, from: &Type, to: &Type, mut rollback: Vec<Stmt>) -> Expr {
    let line = v.line;
    let mut cause = value("__wire_error", line);
    if from != to {
        cause = call("convert", vec![cause], line);
    }
    rollback.push(Stmt::Return(call("Err", vec![cause], line), line));
    let arm = |name: &str, bind: &str, body| Arm {
        line,
        pat: Pat::Variant {
            ty: "Result".into(),
            name: name.into(),
            binds: vec![bind.into()],
        },
        body,
    };
    Expr {
        line,
        kind: ExprKind::Match {
            scrut: Box::new(v),
            arms: vec![
                arm("Ok", "__wire_ok", value("__wire_ok", line)),
                arm(
                    "Err",
                    "__wire_error",
                    Expr {
                        line,
                        kind: ExprKind::Block(Block {
                            stmts: rollback,
                            tail: None,
                        }),
                    },
                ),
            ],
        },
    }
}

#[derive(Default)]
struct Generated {
    types: Vec<StructDef>,
    helpers: Vec<FnDef>,
    bodies: Map<String, Block>,
    test_scopes: Map<String, String>,
}
impl Generated {
    fn define(&mut self, s: StructDef) -> Result<bool, String> {
        if let Some(prev) = self.types.iter().find(|d| d.name == s.name) {
            if prev.fields != s.fields || prev.closes != s.closes {
                return Err(err(
                    "E1402",
                    s.line,
                    format!("conflicting layouts for scope `{}`", s.name),
                ));
            }
            return Ok(false);
        }
        self.types.push(s);
        Ok(true)
    }
}
fn helper(root: &FnDef, name: String, params: Vec<Param>, ret: Option<Type>, body: Block) -> FnDef {
    FnDef {
        name,
        params,
        ret,
        body,
        attrs: vec![],
        is_pub: false,
        bodyless: false,
        effects: None,
        ..root.clone()
    }
}
fn param(name: &str, ty: Type) -> Param {
    Param {
        name: name.into(),
        ty,
        read: false,
    }
}
fn result_error(f: &FnDef) -> Option<&Type> {
    let r = f.ret.as_ref()?;
    (r.name == "Result" && r.args.len() == 2).then(|| &r.args[0])
}

impl Plan<'_> {
    fn build(&self, prog: &Program, g: &mut Generated, app_root: bool) -> Result<(), String> {
        let root = self.root;
        let line = root.line;

        let resources: Set<_> = prog
            .structs
            .iter()
            .filter(|s| s.resource)
            .map(|s| s.name.as_str())
            .collect();
        let resource = |t: &Type| resources.contains(bare(t).name.as_str());
        for &i in &self.order {
            let n = &self.nodes[i];
            if let Some(port) = &n.bind {
                let t = bare(output(n.f));
                if !prog
                    .trait_impls
                    .iter()
                    .any(|imp| imp.trait_name == *port && imp.type_name == t.name)
                    && n.key() != key(t)
                {
                    return Err(err(
                        "E0601",
                        n.f.line,
                        format!(
                            "provider `{}` returns `{}` without an implementation of `{port}`",
                            n.f.name, t.name
                        ),
                    ));
                }
            }
        }
        if !app_root {
            let target = self
                .targets
                .first()
                .copied()
                .filter(|&i| self.nodes[i].key() == key(output(root)))
                .ok_or_else(|| {
                    err(
                        "E0601",
                        line,
                        format!("no provider for root result `{}`", key(output(root))),
                    )
                })?;
            let body = self.construct(Some(target), false, &resource, g)?;
            g.bodies.insert(root.name.clone(), body);
            return Ok(());
        }
        let body = self.construct(None, true, &resource, g)?;
        let mut fields = vec![];
        let mut close_fields = vec![];
        for &i in self.order.iter().rev() {
            let n = &self.nodes[i];
            if n.life != "app" {
                continue;
            }
            let t = output(n.f);
            let name = n.f.name.replace('$', "__");
            if resource(t) {
                close_fields.push((name.clone(), t));
            }
            fields.push((name, t.clone()));
        }
        let closes = if close_fields.is_empty() {
            None
        } else {
            Some(
                result_error(root)
                    .ok_or_else(|| {
                        err(
                            "E0601",
                            line,
                            "an app holding resources needs a Result return type",
                        )
                    })?
                    .name
                    .clone(),
            )
        };
        let unwind = closes.as_ref().map(|_| Unwind {
            fn_name: format!("on_unwind[{}]", self.app),
            line,
            deadline: None,
        });
        let app = StructDef {
            name: self.app.clone(),
            tparams: vec![],
            unique: closes.is_some(),
            resource: closes.is_some(),
            closes: closes.clone(),
            fields,
            line,
            unwind: unwind.clone(),
            attrs: vec![],
            synth_unwind: false,
        };
        if g.define(app)? {
            if let (Some(u), Some(e)) = (unwind, closes) {
                let mut cleanup = empty();
                cleanup.stmts.push(Stmt::LetFields {
                    ty: self.app.clone(),
                    fields: close_fields.iter().map(|(name, _)| name.clone()).collect(),
                    rest: true,
                    value: value("self", line),
                    line,
                });
                cleanup
                    .stmts
                    .extend(close_fields.iter().map(|(name, t)| close(name, t, line)));
                let params = vec![param("self", ty("unique", vec![ty(&self.app, vec![])]))];
                g.helpers.push(helper(
                    root,
                    u.fn_name,
                    params.clone(),
                    None,
                    cleanup.clone(),
                ));
                cleanup.tail = Some(Box::new(call(
                    "Ok",
                    vec![Expr {
                        line,
                        kind: ExprKind::Block(empty()),
                    }],
                    line,
                )));
                g.helpers.push(helper(
                    root,
                    format!("wire$close${}", self.app),
                    params,
                    Some(ty("Result", vec![ty(&e, vec![]), ty("Unit", vec![])])),
                    cleanup,
                ));
            }
        }
        g.bodies.insert(root.name.clone(), body);
        for &i in &self.targets {
            let n = &self.nodes[i];
            if n.life == "app" {
                continue;
            }
            let mut params = vec![param(
                "__wire_app",
                ty("borrow", vec![ty(&self.app, vec![])]),
            )];
            params.extend(root.params.clone());
            let body = self.construct(Some(i), true, &resource, g)?;
            let name = format!("{}_{}", root.name, n.f.name.replace('$', "__"));
            g.helpers
                .push(helper(root, name, params, n.f.ret.clone(), body));
        }
        Ok(())
    }

    // A selected binding has one concrete implementation per root, even
    // when production and test implementations are both linked.
    fn direct_target(&self, i: usize, g: &mut Generated) -> String {
        let f = self.nodes[i].f;
        if !f.params.iter().any(|p| bare(&p.ty).name == "dyn") {
            return f.name.clone();
        }
        let name = format!("wire${}${}", self.root.name, f.name);
        if g.helpers.iter().any(|h| h.name == name) {
            return name;
        }
        let mut concrete = f.clone();
        let mut changed = false;
        for p in &mut concrete.params {
            if bare(&p.ty).name != "dyn" {
                continue;
            }
            let Some(node) = self.edges[i]
                .iter()
                .map(|&e| &self.nodes[e])
                .find(|n| n.key() == key(&p.ty))
            else {
                continue;
            };
            let actual = bare(output(node.f));
            if actual.name == "dyn" {
                continue;
            }
            let mut t = &mut p.ty;
            while t.name != "dyn" {
                t = &mut t.args[0];
            }
            *t = actual.clone();
            changed = true;
        }
        if !changed {
            return f.name.clone();
        }
        struct Fresh;
        impl crate::testlower::Visit for Fresh {
            fn expr(&mut self, e: &mut Expr) {
                match &mut e.kind {
                    ExprKind::Method { site, .. } | ExprKind::StaticCall { site, .. } => {
                        *site = trait_site()
                    }
                    ExprKind::Call { inst, .. } => {
                        let saved = inst.borrow().clone();
                        *inst = inst_site();
                        *inst.borrow_mut() = saved;
                    }
                    _ => {}
                }
            }
        }
        crate::testlower::walk_block(&mut concrete.body, &mut Fresh);
        concrete.name = name.clone();
        concrete.is_pub = false;
        concrete.attrs.retain(|a| a.name != "wire");
        g.helpers.push(concrete);
        name
    }

    /// A constructor for the application, or a direct request entry point.
    /// Only the target's dependency closure is awakened on a request.
    fn construct(
        &self,
        target: Option<usize>,
        app: bool,
        resource: &impl Fn(&Type) -> bool,
        g: &mut Generated,
    ) -> Result<Block, String> {
        let mut block = empty();
        let line = self.root.line;
        let mut values: Map<_, _> = self
            .inputs
            .iter()
            .map(|(k, v)| (k.clone(), value(v, line)))
            .collect();
        let mut live: Vec<(usize, &Type)> = vec![];
        let mut fields = vec![];
        let steps = if let Some(i) = target {
            order(&self.nodes, &self.edges, &[i])?
        } else {
            let starts: Vec<_> = self
                .order
                .iter()
                .copied()
                .filter(|&i| self.nodes[i].life == "app")
                .collect();
            order(&self.nodes, &self.edges, &starts)?
        };
        let returning = if app {
            target.map_or(self.root, |i| self.nodes[i].f)
        } else {
            self.root
        };
        let rollback = |live: &[(usize, &Type)]| {
            live.iter()
                .rev()
                .map(|(i, t)| close(&slot(*i), t, line))
                .collect::<Vec<_>>()
        };
        for i in steps {
            let n = &self.nodes[i];
            let f = n.f;
            let label = f.name.replace('$', "__");
            if app && target.is_some() && n.life == "app" {
                values.insert(n.key(), field("__wire_app", &label, line));
                continue;
            }
            let mut args = vec![];
            for p in &f.params {
                let k = key(&p.ty);
                let arg = values
                    .get(&k)
                    .ok_or_else(|| err("E0601", f.line, format!("unavailable dependency `{k}`")))?;
                if resource(&p.ty) && !matches!(p.ty.name.as_str(), "borrow" | "var") {
                    live.retain(|(j, _)| self.nodes[*j].key() != k);
                }
                args.push(arg.clone());
            }
            let mut v = call(&self.direct_target(i, g), args, f.line);
            if let Some(from) = result_error(f) {
                let to = result_error(returning).ok_or_else(|| {
                    err(
                        "E0601",
                        line,
                        format!("fallible provider `{}` requires a Result root", f.name),
                    )
                })?;
                v = unwrap_result(v, from, to, rollback(&live));
            }
            let name = slot(i);
            block.stmts.push(let_stmt(&name, v));
            let item = value(&name, line);
            values.insert(n.key(), item.clone());
            if target.is_none() && n.life == "app" {
                fields.push((label, item));
            }
            if resource(output(f)) && Some(i) != target {
                live.push((i, output(f)));
            }
        }
        let mut out = if let Some(i) = target {
            block.stmts.extend(rollback(&live));
            value(&slot(i), line)
        } else {
            Expr {
                line,
                kind: ExprKind::StructLit {
                    name: self.app.clone(),
                    fields,
                },
            }
        };
        if result_error(returning).is_some() {
            out = call("Ok", vec![out], line);
        }
        block.tail = Some(Box::new(out));
        Ok(block)
    }
}

pub(crate) fn run(prog: &mut Program) -> Result<(), Vec<String>> {
    let mut generated = Generated::default();
    for mut plan in plans(prog.fns.iter()).map_err(|e| vec![e])? {
        if plan.app == plan.req {
            return Err(vec![err(
                "E1402",
                plan.root.line,
                "application and request scope names must differ",
            )]);
        }
        // Replacing a port may remove fields or change their concrete type.
        // Preserve the source signature but specialize the private layout.
        let is_scope = bare(output(plan.root)).name == plan.app;
        if is_scope && plan.root.attrs.iter().any(|a| a.name == "wire_test") {
            plan.app = format!("{}__{}", plan.app, plan.root.name.replace('$', "__"));
            generated
                .test_scopes
                .insert(plan.root.name.clone(), plan.app.clone());
        }
        plan.build(prog, &mut generated, is_scope)
            .map_err(|e| vec![e])?;
    }
    if generated.bodies.is_empty() {
        return Ok(());
    }
    for f in &mut prog.fns {
        if let Some(body) = generated.bodies.remove(&f.name) {
            if let Some(name) = generated.test_scopes.remove(&f.name) {
                let mut t = f.ret.as_mut().expect("checked scope result");
                if t.name == "Result" && t.args.len() == 2 {
                    t = &mut t.args[1];
                }
                while matches!(t.name.as_str(), "unique" | "own") && t.args.len() == 1 {
                    t = &mut t.args[0];
                }
                t.name = name;
            }
            f.body = body;
            f.bodyless = false;
        }
    }
    prog.structs.extend(generated.types);
    prog.fns.extend(generated.helpers);
    Ok(())
}
