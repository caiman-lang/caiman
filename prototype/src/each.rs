//! `each` cells of `examples` rows (lane 131, DECISIONS 116.131; brief docs/design/OWNER_DECISIONS_BRIEF_V1.md 1.3 A).
//!
//! `examples f { each n in 0..1000 where is_even => true; }` is a property row: the runner expands it into one concrete
//! row per value, and every concrete row is an ordinary examples unit (interpreter and C, its own id `file:line:index`).
//! A cell takes Int-like, Bool and payload-free enum values only; any other parameter type has no generator in v1.
//! A range of at most `FULL` values runs in full; a larger one runs its two ends and `SAMPLED` interior values drawn from
//! the per-row seed (hash of file, row text and run seed, DECISIONS 103.38 (5)). `where g` keeps the values for which the
//! pure function `g` holds; the interpreter evaluates it before the rows are built, so the C engine never runs it. A failing
//! row is shrunk toward the low end of each cell (toward `false`, the first variant, the first list value) by the runner.
//! No error code and no keyword are added: cell type errors are E1401, an unknown `where` function E1402, and "generator
//! starved" is a runner verdict.

use crate::parser::*;
use crate::testlower::{self, Source, UnitSpec};

/// A range of at most this many values runs in full (lane 131 E2).
pub const FULL: i128 = 1000;
/// The interior values of a sampled range (lane 131 E2).
pub const SAMPLED: usize = 200;
/// The values at each end of a sampled range that always run.
const ENDS: i128 = 3;
/// A product of cells above this many rows is sampled: its first and last rows plus `SAMPLED` drawn rows.
const PRODUCT: usize = 1000;

/// One generated value.
#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Int(i64),
    Bool(bool),
    Variant(String, String),
}

impl Val {
    pub fn expr(&self, line: usize) -> Expr {
        let kind = match self {
            Val::Int(n) if *n < 0 => ExprKind::Neg(Box::new(Expr { line, kind: ExprKind::Int(n.unsigned_abs() as i64, int_site()) }), int_site()),
            Val::Int(n) => ExprKind::Int(*n, int_site()),
            Val::Bool(b) => ExprKind::Bool(*b),
            Val::Variant(ty, name) => ExprKind::Variant { ty: ty.clone(), name: name.clone(), args: vec![] },
        };
        Expr { line, kind }
    }
}

/// What values a parameter type can take.
enum Domain {
    Int,
    Bool,
    Enum(String, Vec<String>),
}

const INT_TYPES: &[&str] = &["Int", "Int8", "Int16", "Int32", "Int64", "UInt8", "UInt16", "UInt32", "UInt64"];

fn domain(prog: &Program, ty: &Type) -> Option<Domain> {
    let n = ty.name.as_str();
    if INT_TYPES.contains(&n) {
        return Some(Domain::Int);
    }
    if n == "Bool" {
        return Some(Domain::Bool);
    }
    let e = prog.enums.iter().find(|e| e.name == n)?;
    if e.variants.iter().all(|(_, p)| p.is_empty()) {
        Some(Domain::Enum(e.name.clone(), e.variants.iter().map(|(v, _)| v.clone()).collect()))
    } else {
        None
    }
}

/// The values an integer type holds (`Int` and `Int64` hold every value a literal can write).
fn int_bounds(name: &str) -> Option<(i128, i128)> {
    Some(match name {
        "Int8" => (i8::MIN as i128, i8::MAX as i128),
        "Int16" => (i16::MIN as i128, i16::MAX as i128),
        "Int32" => (i32::MIN as i128, i32::MAX as i128),
        "UInt8" => (0, u8::MAX as i128),
        "UInt16" => (0, u16::MAX as i128),
        "UInt32" => (0, u32::MAX as i128),
        "UInt64" => (0, u64::MAX as i128),
        _ => return None,
    })
}

fn type_text(t: &Type) -> String {
    if t.args.is_empty() {
        t.name.clone()
    } else {
        format!("{}[{}]", t.name, t.args.iter().map(type_text).collect::<Vec<_>>().join(", "))
    }
}

/// One `each` cell, checked: its parameter's domain, its written values (a list) or range, and its guard.
pub struct Cell {
    pub var: String,
    /// The list values in written order (Bool, enum and Int lists).
    pub list: Option<Vec<Val>>,
    pub range: Option<(i64, i64)>,
    pub guard: Option<String>,
}

fn list_val(e: &Expr, dom: &Domain) -> Option<Val> {
    match (&e.kind, dom) {
        (ExprKind::Int(n, _), Domain::Int) => Some(Val::Int(*n)),
        (ExprKind::Neg(x, _), Domain::Int) => match &x.kind {
            ExprKind::Int(n, _) => Some(Val::Int(-*n)),
            _ => None,
        },
        (ExprKind::Bool(b), Domain::Bool) => Some(Val::Bool(*b)),
        (ExprKind::Var(v), Domain::Enum(ty, vs)) if vs.contains(v) => Some(Val::Variant(ty.clone(), v.clone())),
        (ExprKind::Variant { ty: t, name, args }, Domain::Enum(ty, vs)) if t == ty && args.is_empty() && vs.contains(name) => Some(Val::Variant(ty.clone(), name.clone())),
        _ => None,
    }
}

/// The checks of one `each` cell of a row of `examples f` (front end and runner alike). Errors are full diagnostics.
pub fn cell(prog: &Program, f: &FnDef, pos: usize, c: &EachCell) -> Result<Cell, String> {
    let l = c.line;
    let Some(p) = f.params.get(pos) else {
        return Err(format!("error: examples row at line {}: `{}` takes {} argument(s), the row has more (R-TST-3)", l, f.name, f.params.len()));
    };
    if p.ty.name == "var" {
        // B-509 (c): a row's value is a temporary built for the row, never a `var` binding
        return Err(format!(
            "error[E0113]: `{}` takes a `var` parameter, so the argument must be a bare `var` binding or `var` parameter (R-VAR-3) at line {}\nhelp: an `each` cell is a fresh value of the row, not a binding; test a `var` parameter in a `test` block (B-509 (c))",
            f.name, l
        ));
    }
    let ty = testlower::peel(&p.ty);
    let Some(dom) = domain(prog, ty) else {
        return Err(format!(
            "error[E1401]: type mismatch: `each` has no generator for type {} (R-TYP-1) at line {}\nhelp: an `each` cell takes Int-like, Bool and payload-free enum values in v1; write the rows by hand (B-509 (d))",
            type_text(ty),
            l
        ));
    };
    let fits = |v: i64| match int_bounds(&ty.name) {
        Some((lo, hi)) => v as i128 >= lo && v as i128 <= hi,
        None => true,
    };
    let too_wide = |v: i64| {
        format!("error[E1401]: type mismatch: the `each` value {} does not fit {} (R-TYP-1) at line {}\nhelp: keep the range or list inside the parameter's type", v, type_text(ty), l)
    };
    let (list, range) = match &c.set {
        EachSet::Range(lo, hi) => {
            if !matches!(dom, Domain::Int) {
                return Err(format!(
                    "error[E1401]: type mismatch: expected {}, found Int (R-TYP-1) at line {}\nhelp: an `each` range gives Int values; parameter `{}` of `{}` is {}; write a list `[..]`",
                    type_text(ty),
                    l,
                    p.name,
                    f.name,
                    type_text(ty)
                ));
            }
            if lo < hi && !fits(*lo) {
                return Err(too_wide(*lo));
            }
            if lo < hi && !fits(*hi - 1) {
                return Err(too_wide(*hi - 1));
            }
            (None, Some((*lo, *hi)))
        }
        EachSet::List(es) => {
            let mut vals = Vec::new();
            for e in es {
                match list_val(e, &dom) {
                    Some(v) => vals.push(v),
                    None => {
                        return Err(format!(
                            "error[E1401]: type mismatch: expected {}, found `{}` in the `each` list (R-TYP-1) at line {}\nhelp: an `each` list holds literals of the parameter's type (Int, `true`/`false`, or variants without payload)",
                            type_text(ty),
                            testlower::expr_text(e),
                            l
                        ))
                    }
                }
            }
            if let Some(Val::Int(v)) = vals.iter().find(|v| matches!(v, Val::Int(n) if !fits(*n))) {
                return Err(too_wide(*v));
            }
            (Some(vals), None)
        }
    };
    if let Some(g) = &c.guard {
        let Some(gf) = testlower::fn_named(prog, g) else {
            return Err(format!("error[E1402]: unknown function `{}` (R-TYP-2) at line {}\nhelp: `where` names a pure function `fn {}(x: {}): Bool`", g, l, g, type_text(ty)));
        };
        let ok = gf.params.len() == 1 && gf.ret.as_ref().is_some_and(|t| t.name == "Bool") && testlower::peel(&gf.params[0].ty).name == ty.name;
        if !ok {
            return Err(format!("error[E1401]: type mismatch: `where {}` must take one {} and return Bool (R-TYP-1) at line {}", g, type_text(ty), l));
        }
    }
    Ok(Cell { var: c.var.clone(), list, range, guard: c.guard.clone() })
}

/// The front-end check of every `each` cell (lane 131 C3): a row of a function that does not exist is left to the runner.
pub fn check(prog: &Program) -> Vec<String> {
    let mut errs = Vec::new();
    for d in &prog.examples {
        let Some(f) = testlower::fn_named(prog, &d.func) else { continue };
        for r in &d.rows {
            for (pos, c) in &r.each {
                if let Err(e) = cell(prog, f, *pos, c) {
                    errs.push(e);
                }
            }
        }
    }
    errs
}

// ---------------------------------------------------------------------------------------------------------------
// Values.

pub fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// splitmix64: the specified generator of the runner (DECISIONS 103.38 (5)); the same seed gives the same rows everywhere.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed)
    }
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }
    /// A value in `0..n` (`n` > 0).
    fn below(&mut self, n: u128) -> u128 {
        ((self.next() as u128) << 64 | self.next() as u128) % n
    }
}

/// The values a range cell runs: all of a small range; the ends and `SAMPLED` drawn interior values of a large one.
fn range_values(lo: i64, hi: i64, rng: &mut Rng) -> (Vec<Val>, bool) {
    let (lo, hi) = (lo as i128, hi as i128);
    if hi - lo <= FULL {
        return ((lo..hi.max(lo)).map(|v| Val::Int(v as i64)).collect(), true);
    }
    let mut vs: Vec<i128> = (0..ENDS).map(|k| lo + k).chain((1..=ENDS).map(|k| hi - k)).collect();
    let (ilo, span) = (lo + ENDS, (hi - ENDS) - (lo + ENDS));
    let mut seen: std::collections::BTreeSet<i128> = vs.iter().copied().collect();
    let mut tries = 0;
    while seen.len() < vs.len() + SAMPLED && tries < SAMPLED * 20 {
        tries += 1;
        seen.insert(ilo + rng.below(span as u128) as i128);
    }
    vs = seen.into_iter().collect();
    (vs.into_iter().map(|v| Val::Int(v as i64)).collect(), false)
}

/// The guard `g` on each value, evaluated by the interpreter (pure by DECISIONS 103.40): true keeps the value.
pub fn guard_values(prog: &Program, g: &str, vals: &[Val], line: usize) -> Result<Vec<bool>, String> {
    use testlower::{block, call, int, stmt_call, string};
    let rec = |bit: &str| block(vec![stmt_call(line, "__unit", vec![string(line, "ret"), string(line, bit), string(line, "ret"), int(line, 0)])], None);
    let stmts = vals
        .iter()
        .map(|v| Stmt::Expr(Expr { line, kind: ExprKind::If { cond: Box::new(call(line, g, vec![v.expr(line)])), then: rec("1"), els: Some(rec("0")) } }))
        .collect();
    let t = TestDef { name: format!("where {}", g), body: block(stmts, None), line };
    let built = testlower::build(prog, &[UnitSpec { id: 0, src: Source::Test(&t) }])?;
    let checked = crate::front_end_prog(built).map(|(p, _)| p).map_err(|d| d.join("\n"))?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let out = crate::interp::run_unit_until(&checked, None, vec!["0".to_string()], Some(deadline));
    if let Some(e) = out.error {
        return Err(format!("`where {}` stopped: {}", g, e));
    }
    let bits: Vec<bool> = out.units.iter().filter(|u| u.kind == "ret").map(|u| u.name == "1").collect();
    if bits.len() != vals.len() {
        return Err(format!("`where {}` gave {} answers for {} values", g, bits.len(), vals.len()));
    }
    Ok(bits)
}

// ---------------------------------------------------------------------------------------------------------------
// Expansion.

/// One written `each` row and the concrete rows the runner made of it.
pub struct Group {
    /// The `examples` item and the indices of the concrete rows in its expanded row list.
    pub ex: usize,
    pub rows: std::ops::Range<usize>,
    pub template: ExRow,
    pub cells: Vec<Cell>,
    /// The values of the cells for each concrete row, in row order.
    pub values: Vec<Vec<Val>>,
    pub exhaustive: bool,
    /// `exhaustive 1000 of 1000`, `sampled 206 of 1000000, seed 7`, and what each guard skipped.
    pub coverage: String,
}

/// The concrete row of `template` for `vals`: every use of a cell variable, in the cells and the expected value, becomes
/// the value.
pub fn concrete(template: &ExRow, cells: &[Cell], vals: &[Val]) -> ExRow {
    struct Subst<'a>(&'a [(String, Expr)]);
    impl testlower::Visit for Subst<'_> {
        fn expr(&mut self, e: &mut Expr) {
            if let ExprKind::Var(n) = &e.kind {
                if let Some((_, v)) = self.0.iter().find(|(k, _)| k == n) {
                    *e = v.clone();
                }
            }
        }
    }
    let l = template.line;
    let map: Vec<(String, Expr)> = cells.iter().zip(vals).map(|(c, v)| (c.var.clone(), v.expr(l))).collect();
    let mut row = template.clone();
    row.each.clear();
    let mut s = Subst(&map);
    for c in row.cells.iter_mut() {
        testlower::walk_expr(c, &mut s);
    }
    if let Want::Value(w) = &mut row.want {
        testlower::walk_expr(w, &mut s);
    }
    row
}

fn plan(prog: &Program, d: &ExamplesDef, row: &ExRow, file: &str, seed: u64) -> Result<(Vec<Cell>, Vec<Vec<Val>>, bool, String), String> {
    let f = testlower::fn_named(prog, &d.func).ok_or_else(|| format!("error: examples at line {}: no function `{}` (R-TST-3)", d.line, d.func))?;
    let mut rng = Rng::new(fnv(&format!("{}\n{}\n{}", file, testlower::row_text(row), seed)));
    let mut cells = Vec::new();
    let mut doms: Vec<Vec<Val>> = Vec::new();
    let mut exhaustive = true;
    let mut notes: Vec<String> = Vec::new();
    let mut total: u128 = 1;
    for (pos, c) in &row.each {
        let cl = cell(prog, f, *pos, c)?;
        let vals = match (&cl.list, cl.range) {
            (Some(l), _) => {
                total = total.saturating_mul(l.len() as u128);
                l.clone()
            }
            (None, Some((lo, hi))) => {
                total = total.saturating_mul((hi as i128 - lo as i128).max(0) as u128);
                let (v, full) = range_values(lo, hi, &mut rng);
                exhaustive &= full;
                v
            }
            _ => vec![],
        };
        let vals = match &cl.guard {
            Some(g) => {
                let keep = guard_values(prog, g, &vals, row.line)?;
                let kept: Vec<Val> = vals.iter().zip(&keep).filter(|(_, k)| **k).map(|(v, _)| v.clone()).collect();
                // DECISIONS 103.38 (1): a guard that keeps under a tenth of the candidates starves the row
                if kept.is_empty() || kept.len() * 10 < vals.len() {
                    return Err(format!("generator starved: {} of {} values of `{}` pass `where {}` (DECISIONS 103.38)", kept.len(), vals.len(), c.var, g));
                }
                notes.push(format!("`where {}` skipped {}", g, vals.len() - kept.len()));
                kept
            }
            None => vals,
        };
        if vals.is_empty() {
            return Err(format!("`each {}` has no values", c.var));
        }
        doms.push(vals);
        cells.push(cl);
    }
    // the product of the cells, smallest first (DECISIONS 103.38 (2)); sampled past `PRODUCT` rows
    let sizes: Vec<usize> = doms.iter().map(|d| d.len()).collect();
    let n: u128 = sizes.iter().fold(1u128, |a, &s| a.saturating_mul(s as u128));
    let tuple = |mut k: u128| -> Vec<usize> {
        let mut t = vec![0; sizes.len()];
        for i in (0..sizes.len()).rev() {
            t[i] = (k % sizes[i] as u128) as usize;
            k /= sizes[i] as u128;
        }
        t
    };
    let picks: Vec<u128> = if n <= PRODUCT as u128 {
        (0..n).collect()
    } else {
        exhaustive = false;
        let mut s: std::collections::BTreeSet<u128> = [0, n - 1].into_iter().collect();
        let mut tries = 0;
        while s.len() < SAMPLED + 2 && tries < SAMPLED * 20 {
            tries += 1;
            s.insert(rng.below(n));
        }
        s.into_iter().collect()
    };
    let values: Vec<Vec<Val>> = picks.into_iter().map(|k| tuple(k).iter().enumerate().map(|(i, &j)| doms[i][j].clone()).collect()).collect();
    let mut coverage = if exhaustive { format!("exhaustive {} of {}", values.len(), total) } else { format!("sampled {} of {}, seed {}", values.len(), total, seed) };
    for note in notes {
        coverage.push_str(&format!(", {}", note));
    }
    Ok((cells, values, exhaustive, coverage))
}

/// Replaces every `each` row of `prog` by its concrete rows. Rows that cannot be expanded are removed and returned with
/// their message (the runner reports them as errors).
pub fn expand(prog: &mut Program, file: &str, seed: u64) -> (Vec<Group>, Vec<(usize, ExRow, String)>) {
    let mut groups = Vec::new();
    let mut errors = Vec::new();
    for ei in 0..prog.examples.len() {
        if prog.examples[ei].rows.iter().all(|r| r.each.is_empty()) {
            continue;
        }
        let d = prog.examples[ei].clone();
        let mut rows = Vec::new();
        for r in &d.rows {
            if r.each.is_empty() {
                rows.push(r.clone());
                continue;
            }
            match plan(prog, &d, r, file, seed) {
                Ok((cells, values, exhaustive, coverage)) => {
                    let start = rows.len();
                    rows.extend(values.iter().map(|v| concrete(r, &cells, v)));
                    groups.push(Group { ex: ei, rows: start..rows.len(), template: r.clone(), cells, values, exhaustive, coverage });
                }
                Err(m) => errors.push((ei, r.clone(), m)),
            }
        }
        prog.examples[ei].rows = rows;
    }
    (groups, errors)
}

/// The values below `cur` that a shrink round tries for cell `i`, smallest first: for a range, 64 evenly spaced values
/// above `floor` (the largest value known to pass) and the 8 values just below `cur`; for a list, the values written
/// before `cur`. Each candidate passes the cell's guard.
pub fn shrink_candidates(prog: &Program, g: &Group, i: usize, cur: &Val, floor: Option<i64>) -> Result<Vec<Val>, String> {
    let c = &g.cells[i];
    let mut vals: Vec<Val> = match (&c.list, c.range, cur) {
        (Some(l), _, _) => l.iter().take_while(|v| *v != cur).take(64).cloned().collect(),
        (None, Some((lo, _)), Val::Int(cur)) => {
            let base = floor.map_or(lo as i128, |f| f as i128 + 1);
            let span = *cur as i128 - base;
            if span <= 0 {
                return Ok(vec![]);
            }
            let mut s: std::collections::BTreeSet<i128> = (0..64).map(|j| base + span * j / 64).collect();
            s.extend((1..=8).map(|k| *cur as i128 - k).filter(|v| *v >= base));
            s.into_iter().filter(|v| *v < *cur as i128).map(|v| Val::Int(v as i64)).collect()
        }
        _ => vec![],
    };
    vals.dedup();
    if let Some(gname) = &c.guard {
        let keep = guard_values(prog, gname, &vals, g.template.line)?;
        vals = vals.into_iter().zip(keep).filter(|(_, k)| *k).map(|(v, _)| v).collect();
    }
    Ok(vals)
}

/// Lane 500 (DECISIONS 117.500, B-1688): the substitution of a cell reaches the index and the value of an index assignment.
#[cfg(test)]
mod walk_index_assign_tests {
    use super::*;

    #[test]
    fn walk_index_assign_a_cell_variable_in_the_value_and_the_index_is_substituted() {
        // A block cell: `{ var v = [0, 0]; v[n + 0] = n + 1; v[0] }` with n = 1.
        let prog = parse("pub fn main() {\n    let c = { var v = [0, 0]; v[n + 0] = n + 1; v[0] };\n}\n").expect("parses");
        let main = prog.fns.iter().find(|f| f.name == "main").expect("main");
        let Stmt::Let { value, .. } = &main.body.stmts[0] else { panic!("a let") };
        let template = ExRow { cells: vec![value.clone()], want: Want::Nothing, line: 1, each: vec![] };
        let cell = Cell { var: "n".to_string(), list: Some(vec![Val::Int(1)]), range: None, guard: None };
        let row = concrete(&template, &[cell], &[Val::Int(1)]);
        let ExprKind::Block(b) = &row.cells[0].kind else { panic!("a block cell") };
        let Stmt::IndexAssign { index, value, .. } = &b.stmts[1] else { panic!("an index assignment, got {:?}", b.stmts[1]) };
        let ExprKind::Binary { lhs: ilhs, .. } = &index.kind else { panic!("a sum, got {:?}", index) };
        assert!(matches!(ilhs.kind, ExprKind::Int(1, _)), "the index is substituted: {:?}", ilhs);
        let ExprKind::Binary { lhs, .. } = &value.kind else { panic!("a sum, got {:?}", value) };
        assert!(matches!(lhs.kind, ExprKind::Int(1, _)), "the value is substituted: {:?}", lhs);
    }
}
