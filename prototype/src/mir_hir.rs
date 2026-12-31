//! HIR facts (docs/design/COMPILER_ARCH.md section 1, `FnFacts`): what the checked AST says about each function, kept in a table
//! instead of being re-derived by the next stage. Lane 017 builds the table; nothing consumes the range facts yet.
//!
//! `types.rs` returns only diagnostics and does not export its types, so the lowering re-types the already checked
//! tree as it walks it, with a small, conservative typer: a value it cannot type is `Unknown` and is never checked for
//! ownership. This file is the declarations side of that: `Ctx` (what the program declares, the shared types), `class_of`
//! (type to ownership class), the result types of builtins, and the per-function table `FnFacts`. The types and classes
//! of the locals themselves are on `MirFn::locals`.

use crate::mir::Class;
use crate::parser::{BinOp, Expr, ExprKind, FnDef, IntTy, Program, Type};
use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasherDefault, Hasher};
use std::rc::Rc;

/// A small multiplicative hasher for the identifier-keyed tables of this pass and of the lowering: std's SipHash showed
/// at 4 percent of the 100k-line profile, and the keys are short names the program itself supplies.
#[derive(Default, Clone, Copy)]
pub struct FastHasher(u64);

impl Hasher for FastHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0.rotate_left(5) ^ *b as u64).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }
}

pub type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FastHasher>>;

/// A type shared by the facts table and the locals of the MIR.
pub type Ty = Rc<Type>;

/// A fact about an integer operation, stored for check elimination later (docs/plans/SQUEEZE_COMPILER.md rank 5). Not used yet.
#[derive(Debug, Clone, PartialEq)]
pub enum RangeFact {
    /// `a op b` on `ty`, with the literal operands known (`None` for a non-literal operand).
    IntOp { line: usize, op: BinOp, ty: IntTy, lhs: Option<i64>, rhs: Option<i64> },
    /// `while var < bound` (or `<=`): the loop variable and what bounds it, as written (`bytes_len(buf)`, `n`, `10`).
    LoopBound { line: usize, var: String, bound: String },
    /// A `bytes_*` access whose index is a loop variable: the buffer and the variable.
    ByteIndex { line: usize, buf: String, index: String },
}

#[derive(Debug, Clone, Default)]
pub struct FnFacts {
    /// Declared effects, or the inferred set for a private function without a `with` clause.
    pub effects: Vec<String>,
    pub effects_inferred: bool,
    /// Return type, `None` for a function without one (Unit).
    pub ret: Option<Ty>,
    pub ranges: Vec<RangeFact>,
    /// Calls to user functions, as indices into `Program::fns` (the call graph a later inliner needs).
    pub callees: Vec<u32>,
    /// `Suspend` is in the effect row.
    pub may_suspend: bool,
    /// How many expressions the typer could not type (a measure of the table's coverage).
    pub untyped: usize,
    pub typed: usize,
    /// The untyped expressions by cause: the expression kind (a call by callee name). Lane 026.
    pub untyped_by: BTreeMap<String, usize>,
}

/// Program-wide declarations the typer looks things up in.
pub struct Ctx<'a> {
    /// Name to (index in `Program::fns`, definition, return type shared once asked for).
    pub fns: FastMap<&'a str, (u32, &'a FnDef, std::cell::OnceCell<Ty>)>,
    /// The struct and enum names as types, shared.
    pub named: FastMap<&'a str, Ty>,
    pub structs: FastMap<&'a str, &'a crate::parser::StructDef>,
    /// Field types of each struct, shared.
    pub fields: FastMap<&'a str, FastMap<&'a str, Ty>>,
    pub enums: FastMap<&'a str, &'a crate::parser::EnumDef>,
    pub statics: FastMap<&'a str, Ty>,
    pub k: Consts,
}

/// The types the typer returns over and over, built once.
pub struct Consts {
    pub ints: Vec<Ty>,
    pub boolean: Ty,
    pub string: Ty,
    pub unit: Ty,
    pub channel: Ty,
    pub arena: Ty,
    pub never: Ty,
    pub int: Ty,
    pub bytes_unique: Ty,
    pub bytes_borrow: Ty,
    pub result_unit: Ty,
    /// The slot a constructor does not fill (`Ok(x)` has no error, `None` no payload): `class_of_type` ignores it.
    pub hole: Ty,
    pub io_file: Ty,
    pub io_listener: Ty,
    pub io_conn: Ty,
    pub io_int: Ty,
}

fn mk(name: &str, args: Vec<Ty>) -> Ty {
    Rc::new(Type { name: name.to_string(), args: args.into_iter().map(|a| (*a).clone()).collect(), source: None, region: None })
}

impl<'a> Ctx<'a> {
    pub fn new(prog: &'a Program) -> Ctx<'a> {
        let unit = mk("Unit", vec![]);
        let io = mk("IoError", vec![]);
        let int = mk("Int", vec![]);
        let uniq = |n: &str| mk("unique", vec![mk(n, vec![])]);
        let k = Consts {
            ints: ["Int", "Int8", "Int16", "Int32", "Int64", "UInt8", "UInt16", "UInt32", "UInt64", "Float"].iter().map(|n| mk(n, vec![])).collect(),
            boolean: mk("Bool", vec![]),
            string: mk("Str", vec![]),
            channel: mk("Channel", vec![]),
            arena: mk("Arena", vec![]),
            never: mk("Never", vec![]),
            bytes_unique: uniq("Bytes"),
            bytes_borrow: mk("borrow", vec![mk("Bytes", vec![])]),
            result_unit: mk("Result", vec![mk("Error", vec![]), unit.clone()]),
            hole: mk(HOLE, vec![]),
            io_file: mk("Result", vec![io.clone(), uniq("File")]),
            io_listener: mk("Result", vec![io.clone(), uniq("Listener")]),
            io_conn: mk("Result", vec![io.clone(), uniq("Conn")]),
            io_int: mk("Result", vec![io, int.clone()]),
            int,
            unit,
        };
        let fns: FastMap<&str, (u32, &FnDef, std::cell::OnceCell<Ty>)> =
            prog.fns.iter().enumerate().map(|(i, f)| (f.name.as_str(), (i as u32, f, std::cell::OnceCell::new()))).collect();
        let mut named: FastMap<&str, Ty> = FastMap::default();
        for s in &prog.structs {
            named.insert(s.name.as_str(), mk(&s.name, vec![]));
        }
        for e in &prog.enums {
            named.insert(e.name.as_str(), mk(&e.name, vec![]));
        }
        Ctx {
            fns,
            named,
            structs: prog.structs.iter().map(|s| (s.name.as_str(), s)).collect(),
            fields: prog
                .structs
                .iter()
                .map(|s| (s.name.as_str(), s.fields.iter().map(|(n, t)| (n.as_str(), Rc::new(t.clone()))).collect()))
                .collect(),
            enums: prog.enums.iter().map(|e| (e.name.as_str(), e)).collect(),
            statics: prog.statics.iter().map(|s| (s.name.as_str(), Rc::new(s.ty.clone()))).collect(),
            k,
        }
    }
}

/// Whether a partial `Result` or `Option` type still has an unfilled slot.
pub fn has_hole(t: &Type) -> bool {
    t.name == HOLE || (matches!(t.name.as_str(), "Result" | "Option") && t.args.iter().any(has_hole))
}

pub fn show(t: &Option<Ty>) -> String {
    match t {
        None => "?".to_string(),
        Some(t) => show_ty(t),
    }
}

pub fn show_ty(t: &Type) -> String {
    match t.name.as_str() {
        "unique" | "borrow" | "var" if t.args.len() == 1 => format!("{} {}", t.name, show_ty(&t.args[0])),
        _ if t.args.is_empty() => t.name.clone(),
        _ => format!("{}[{}]", t.name, t.args.iter().map(show_ty).collect::<Vec<_>>().join(", ")),
    }
}

/// The name of the unfilled slot of a partial `Result` or `Option` type (lane 194).
pub const HOLE: &str = "_";

const PLAIN: &[&str] = &[
    "Int", "Int8", "Int16", "Int32", "Int64", "UInt8", "UInt16", "UInt32", "UInt64", "Float", "Bool", "Unit", "Channel",
    "Sender", "Receiver", "Arena", "Never",
];

/// The ownership class of a type (the checker's modes, R-OWN-2 to R-OWN-10, read off the declarations).
pub fn class_of(t: &Option<Ty>, cx: &Ctx) -> Class {
    match t {
        None => Class::Unknown,
        Some(t) => {
            // The shared constants cover most bindings; a pointer test beats the name tests.
            if cx.k.ints.iter().any(|i| Rc::ptr_eq(i, t)) || Rc::ptr_eq(&cx.k.boolean, t) || Rc::ptr_eq(&cx.k.unit, t) || Rc::ptr_eq(&cx.k.channel, t) {
                return Class::Plain;
            }
            if Rc::ptr_eq(&cx.k.string, t) {
                return Class::Counted;
            }
            class_of_type(t, cx)
        }
    }
}

fn is_user_adt(name: &str, cx: &Ctx) -> bool {
    cx.structs.contains_key(name) || cx.enums.contains_key(name)
}

fn is_join_handle(t: &Type, cx: &Ctx) -> bool {
    t.name == "Handle" && (!t.args.is_empty() || !is_user_adt("Handle", cx))
}

fn class_of_type(t: &Type, cx: &Ctx) -> Class {
    match t.name.as_str() {
        "borrow" => Class::Borrow,
        "unique" => match t.args.first().map(|a| class_of_type(a, cx)) {
            Some(Class::Resource) => Class::Resource,
            Some(Class::Unknown) | None => Class::Unknown,
            Some(_) => Class::Unique,
        },
        // R-OWN-2: `Bytes` and `Vec[T]` are the `unique` values; a `var` binding holds one.
        "var" | "Bytes" | "Vec" => Class::Unique,
        // R-CHN-3: a receiver end is unique, never cloned. R-SCP-1: `join` consumes a join handle. A handle inside a `Result`
        // or `Option` is not followed: `r?` copies one out and the copies share the riverflow (lane 134, tests/programs/rf134_*).
        // B-1713: a user-declared type named `Handle` takes precedence over the builtin join `Handle[T]`.
        "Receiver" => Class::Unique,
        _ if is_join_handle(t, cx) => Class::Unique,
        "File" | "Conn" | "Listener" => Class::Resource,
        // Lane 342 (D2): the Classified wrapper is erased, so it owns what its payload (`Int` or `Str`) owns.
        "Classified" if t.args.len() == 1 => class_of_type(&t.args[0], cx),
        n if PLAIN.contains(&n) => Class::Plain,
        "Str" | "String" => Class::Counted,
        "Result" | "Option" | "Cell" => {
            let mut unknown = false;
            for a in &t.args {
                if a.name == HOLE || is_join_handle(a, cx) {
                    continue;
                }
                match class_of_type(a, cx) {
                    c if c.owned() => return Class::Unique,
                    Class::Unknown => unknown = true,
                    _ => {}
                }
            }
            if unknown {
                Class::Unknown
            } else {
                Class::Counted
            }
        }
        n => match cx.structs.get(n) {
            Some(s) if s.resource => Class::Resource,
            Some(s) if s.unique => Class::Unique,
            Some(_) => Class::Counted,
            // B-953: a `unique enum` value is owned wherever its type is known (R-OWN-10); a plain enum stays Counted.
            None => match cx.enums.get(n) {
                Some(e) if e.unique => Class::Unique,
                Some(_) => Class::Counted,
                None => Class::Unknown,
            },
        },
    }
}

/// The type behind a mode marker (`unique T` is a `T`), for field and payload lookups.
pub fn strip(t: &Type) -> &Type {
    match t.name.as_str() {
        "unique" | "borrow" | "var" if t.args.len() == 1 => strip(&t.args[0]),
        _ => t,
    }
}

/// What the lowering asks of the facts layer: effects and return type of a function, the shared types of the common
/// cases, and the type of a builtin's result.
pub fn base_facts(f: &FnDef, cx: &Ctx, inferred: &BTreeMap<String, Vec<String>>) -> FnFacts {
    let mut facts = FnFacts::default();
    match (&f.effects, inferred.get(&f.name)) {
        (Some(e), _) => facts.effects = e.clone(),
        (None, Some(e)) => {
            facts.effects = e.clone();
            facts.effects_inferred = true;
        }
        (None, None) => {}
    }
    facts.may_suspend = facts.effects.iter().any(|e| e == "Suspend");
    facts.ret = f.ret.as_ref().map(|t| cx.share(t));
    facts
}

impl<'a> Ctx<'a> {
    pub fn int(&self, t: IntTy) -> Ty {
        self.k.ints[t as usize].clone()
    }

    pub fn boolean(&self) -> Ty {
        self.k.boolean.clone()
    }

    pub fn unit(&self) -> Ty {
        self.k.unit.clone()
    }

    pub fn channel(&self) -> Ty {
        self.k.channel.clone()
    }

    /// The receiving end `let (tx, rx) = channel(..)` binds: unique (R-CHN-3); its element type is not in the AST.
    pub fn receiver_end(&self) -> Ty {
        mk("unique", vec![mk("Receiver", vec![])])
    }

    pub fn arena(&self) -> Ty {
        self.k.arena.clone()
    }

    pub fn result_unit(&self) -> Ty {
        self.k.result_unit.clone()
    }

    /// A struct or enum name as a type, shared.
    pub fn named(&self, n: &str) -> Ty {
        match self.named.get(n) {
            Some(t) => t.clone(),
            None => mk(n, vec![]),
        }
    }

    /// A declared type, shared when it is one of the common argument-free names.
    pub fn share(&self, t: &Type) -> Ty {
        if t.args.is_empty() && t.source.is_none() && t.region.is_none() {
            match t.name.as_str() {
                "Int" => return self.k.ints[0].clone(),
                "Bool" => return self.k.boolean.clone(),
                "Str" => return self.k.string.clone(),
                "Unit" => return self.k.unit.clone(),
                n => {
                    if let Some(s) = self.named.get(n) {
                        return s.clone();
                    }
                }
            }
        }
        Rc::new(t.clone())
    }

    /// The return type of a user function, shared across its call sites.
    pub fn ret_of(&self, cell: &std::cell::OnceCell<Ty>, f: &FnDef) -> Ty {
        cell.get_or_init(|| match &f.ret {
            Some(t) => self.share(t),
            None => self.k.unit.clone(),
        })
        .clone()
    }

    pub fn field_ty(&self, owner: &Option<Ty>, field: &str) -> Option<Ty> {
        let o = owner.as_ref()?;
        self.fields.get(strip(o).name.as_str()).and_then(|m| m.get(field)).cloned()
    }

    /// The type of a value that comes from either of two branches: a `Never` branch gives way to the other, the holes
    /// of a partial `Result` or `Option` are filled from the other side, and a side the facts could not type leaves the
    /// join untyped when the typed side still has a hole (the untyped side may fill it with an owned value).
    pub fn join(&self, a: Option<Ty>, b: Option<Ty>) -> Option<Ty> {
        match (a, b) {
            (Some(a), Some(b)) => self.join_ty(&a, &b),
            // The untyped side may hold anything, so a `Never` or partial side alone says nothing about the value.
            (Some(t), None) | (None, Some(t)) => (!has_hole(&t) && t.name != "Never").then_some(t),
            (None, None) => None,
        }
    }

    /// `None` when the two shapes disagree (a class cannot be told from either).
    fn join_ty(&self, a: &Ty, b: &Ty) -> Option<Ty> {
        if Rc::ptr_eq(a, b) || b.name == "Never" {
            return Some(a.clone());
        }
        if a.name == "Never" || a.name == HOLE {
            return Some(b.clone());
        }
        if b.name == HOLE {
            return Some(a.clone());
        }
        // `unique T` and `T` are one value seen with and without its mode: keep the owned form.
        if a.name == "unique" && b.name != "unique" && a.args.len() == 1 {
            return self.join_ty(&Rc::new(a.args[0].clone()), b).map(|_| a.clone());
        }
        if b.name == "unique" && a.name != "unique" && b.args.len() == 1 {
            return self.join_ty(a, &Rc::new(b.args[0].clone())).map(|_| b.clone());
        }
        if a.name != b.name || a.args.len() != b.args.len() {
            return None;
        }
        if a.args.is_empty() {
            return Some(a.clone());
        }
        let mut args = Vec::with_capacity(a.args.len());
        for (x, y) in a.args.iter().zip(&b.args) {
            args.push(self.join_ty(&Rc::new(x.clone()), &Rc::new(y.clone()))?);
        }
        Some(mk(&a.name, args))
    }

    /// The type of the payload binders of a pattern over a value of type `scrut`.
    pub fn payload_types(&self, tn: &str, vname: &str, scrut: &Option<Ty>, n: usize) -> Vec<Option<Ty>> {
        // A user enum wins (a variant named `Some` shadows the builtin, 116 O7); a variant written without its enum
        // (`Go(k)`) names the scrutinee's enum.
        let en = if self.enums.contains_key(tn) { tn } else { scrut.as_ref().map_or(tn, |t| strip(t).name.as_str()) };
        if let Some((_, ts)) = self.enums.get(en).and_then(|e| e.variants.iter().find(|(v, _)| v == vname)) {
            return ts.iter().map(|t| Some(self.share(t))).collect();
        }
        let args = scrut.as_ref().map(|t| strip(t).args.as_slice()).unwrap_or(&[]);
        let slot = |a: Option<&Type>| vec![a.filter(|a| a.name != HOLE).map(|a| Rc::new(a.clone()))];
        if tn == "Result" || vname == "Ok" || vname == "Err" {
            // `Result[E, T]`: Err carries E, Ok carries T.
            return slot(if vname == "Ok" { args.get(1) } else { args.first() });
        }
        if tn == "Option" || vname == "Some" {
            return slot(args.first());
        }
        vec![None; n]
    }

    /// The result type of a builtin, for the ones whose class matters (resources, Bytes, Results of them).
    pub fn builtin_ret(&self, name: &str, first: Option<Ty>) -> Option<Ty> {
        let k = &self.k;
        match name {
            "print" | "eprint" | "__bench" | "__unit" | "log" | "raw_line" | "cancel" | "disk_sync" | "yield" | "bytes_set" | "bytes_clear" | "bytes_truncate" | "bytes_copy" | "bytes_put_i16"
            | "bytes_put_i32" | "bytes_put_i64" | "bytes_put_be" | "bytes_push_be" | "bytes_push_copy" => Some(k.unit.clone()),
            "channel" => Some(k.channel.clone()),
            "send" | "__cls_audit_send" => Some(k.result_unit.clone()),
            "recv" => first.and_then(|t| strip(&t).args.first().map(|a| Rc::new(a.clone()))),
            "try_recv" => first.and_then(|t| strip(&t).args.first().filter(|a| a.name != HOLE).map(|a| mk("Option", vec![Rc::new(a.clone())]))),
            "len" | "to_int" | "float_bits" | "now" | "wall_clock_ms" | "monotonic_ms" | "runtime_stat" | "bytes_len" | "bytes_get_be" | "bytes_cap" | "bytes_put_text_int" | "widen" | "file_size" | "wrapping_add" | "wrapping_sub" | "wrapping_mul" | "bytes_hash64" | "str_hash64" => Some(k.int.clone()),
            // The fixed-width results (types.rs, the Bytes builtin table); `ints` is in the order of `IntTy`.
            "bytes_get" => Some(k.ints[5].clone()),
            "bytes_get_i16" => Some(k.ints[2].clone()),
            "bytes_get_i32" => Some(k.ints[3].clone()),
            "bytes_get_i64" => Some(k.ints[4].clone()),
            "bytes_get_i8" => Some(k.ints[1].clone()),
            "bytes_get_u16" => Some(k.ints[6].clone()),
            "bytes_get_u32" => Some(k.ints[7].clone()),
            "bytes_get_u64" => Some(k.ints[8].clone()),
            "crc32c" | "crc32c_update" => Some(k.ints[7].clone()),
            "bytes_eq" | "bytes_eq_str" => Some(k.boolean.clone()),
            "bytes_new" | "bytes_new_in" | "bytes_with_cap" | "bytes_from_str" => Some(k.bytes_unique.clone()),
            "slice" => Some(k.bytes_borrow.clone()),
            "file_open" | "file_open_read" | "file_create" | "file_open_append" | "dir_lock" => Some(k.io_file.clone()),
            "tcp_listen" | "tcp_listen_at" => Some(k.io_listener.clone()),
            "tcp_accept" | "tcp_connect" | "tcp_connect_to" => Some(k.io_conn.clone()),
            "tcp_read" | "stdin_read" | "tcp_write" | "tcp_sendfile" | "tcp_peer_ip4" | "tcp_listener_port" | "file_read_at" | "file_append" | "file_sync" | "file_truncate" => {
                Some(k.io_int.clone())
            }
            // Lane 074: the path operations; `dir_create`, `dir_sync` and `file_unlink` return Unit (approximated as Int, like `file_sync`).
            "dir_create" | "dir_sync" | "file_unlink" | "file_mtime" | "file_rename" | "file_replace" => Some(k.io_int.clone()),
            "dir_list" => Some(mk("Result", vec![mk("IoError", vec![]), k.bytes_unique.clone()])),
            "arg" | "int_str" => Some(k.string.clone()),
            "float" | "floor" | "ceil" | "round" | "sqrt" | "abs" | "float_from_bits" => Some(k.ints[IntTy::Float as usize].clone()),
            "exit" => Some(k.never.clone()),
            "net_deadline" | "test_clock_advance" => Some(k.unit.clone()),
            // Lane 194 (M2): the constructors, with the slot they do not fill left as a hole.
            "Ok" => first.map(|t| mk("Result", vec![k.hole.clone(), t])),
            "Err" => first.map(|t| mk("Result", vec![t, k.hole.clone()])),
            "Some" => first.map(|t| mk("Option", vec![t])),
            "None" => Some(mk("Option", vec![k.hole.clone()])),
            // `own` of a borrow gives the borrowed value (a counted one, or a copy of a buffer), anything else is unchanged.
            "own" => first.map(|t| if t.name == "borrow" && t.args.len() == 1 { Rc::new(t.args[0].clone()) } else { t }),
            "vec_len" => Some(k.int.clone()),
            "vec_push" | "vec_swap" | "vec_clear" => Some(k.unit.clone()),
            "vec_new" | "vec_fill" => Some(mk("Vec", vec![k.hole.clone()])),
            "vec_pop" => Some(mk("Option", vec![k.hole.clone()])),
            "net_call" => Some(mk("Result", vec![k.string.clone(), k.string.clone()])),
            "parse_int" => Some(mk("Result", vec![mk("ConvertError", vec![]), k.int.clone()])),
            "str_from_bytes" => Some(mk("Result", vec![mk("IoError", vec![]), k.string.clone()])),
            "path_from_bytes" => Some(mk("Result", vec![mk("ConvertError", vec![]), k.string.clone()])),
            "disk_write" => Some(k.unit.clone()),
            _ => None,
        }
    }
}

pub fn lit(e: &Expr) -> Option<i64> {
    match &e.kind {
        ExprKind::Int(n, _) => Some(*n),
        _ => None,
    }
}

/// A short source-like rendering of a bound expression.
pub fn render(e: &Expr) -> String {
    match &e.kind {
        ExprKind::Int(n, _) => n.to_string(),
        ExprKind::Var(v) => v.clone(),
        ExprKind::Call { name, args, .. } => format!("{}({})", name, args.iter().map(render).collect::<Vec<_>>().join(", ")),
        ExprKind::Field { base, name } => format!("{}.{}", render(base), name),
        _ => "<expr>".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lower_ok(src: &str) -> (crate::parser::Program, crate::mir::MirProgram) {
        let prog = crate::parser::parse(src).expect("parses");
        let rep = crate::checker::check(&prog);
        assert!(rep.errors.is_empty(), "{:?}", rep.errors);
        let (m, _) = crate::mir_lower::lower(&prog, &rep.inferred);
        (prog, m)
    }

    #[test]
    fn b1713_user_struct_handle_is_counted_and_copied_cleanly_while_builtin_handle_stays_unique() {
        // User `struct Handle` copied across two calls must be Class::Counted, verify cleanly, and run in MIR executor.
        let user_src = "struct Handle { fd: Int }\nfn fd_of(h: Handle): Int { h.fd }\npub fn main() {\n    let h = Handle { fd: 7 };\n    let a = fd_of(h);\n    let b = fd_of(h);\n    print(a + b);\n}\n";
        let (prog, m) = lower_ok(user_src);
        let main = m.fns.iter().find(|f| f.name == "main").expect("main");
        let h_local = main.locals.iter().find(|l| l.user && l.name == "h").expect("h");
        assert_eq!(h_local.class, Class::Counted, "user struct Handle must be Counted");
        assert_eq!(crate::mir_verify::verify(&m), Vec::<String>::new(), "MIR verifier must accept copied user struct Handle");
        let interp = crate::interp::run(&prog);
        let mir = crate::interp::run_mir(&prog, &m, None, Vec::new());
        assert!(mir.error.is_none(), "MIR exec failed: {:?}", mir.error);
        assert_eq!(mir.trace, interp.trace);

        // Builtin `Handle[T]` from `spawn` stays Class::Unique.
        let spawn_src = "fn helper(n: Int): Int { n * 2 }\npub fn main() with Spawn, Suspend {\n    let h = spawn helper(3);\n    print(h.join());\n}\n";
        let (_prog2, m2) = lower_ok(spawn_src);
        let main2 = m2.fns.iter().find(|f| f.name == "main").expect("main");
        let h2 = main2.locals.iter().find(|l| l.user && l.name == "h").expect("h");
        assert_eq!(h2.class, Class::Unique, "builtin spawn Handle[Int] must remain Class::Unique");
        assert_eq!(crate::mir_verify::verify(&m2), Vec::<String>::new());

        // User `enum Handle` is also Counted and copied cleanly.
        let enum_src = "enum Handle { A(Int), B }\nfn val(h: Handle): Int { match h { Handle::A(n) => n, Handle::B => 0 } }\npub fn main() {\n    let h = Handle::A(5);\n    print(val(h) + val(h));\n}\n";
        let (prog3, m3) = lower_ok(enum_src);
        let main3 = m3.fns.iter().find(|f| f.name == "main").expect("main");
        let h3 = main3.locals.iter().find(|l| l.user && l.name == "h").expect("h");
        assert_eq!(h3.class, Class::Counted, "user enum Handle must be Counted");
        assert_eq!(crate::mir_verify::verify(&m3), Vec::<String>::new());
        let mir3 = crate::interp::run_mir(&prog3, &m3, None, Vec::new());
        assert!(mir3.error.is_none(), "MIR exec failed: {:?}", mir3.error);
        assert_eq!(mir3.trace, crate::interp::run(&prog3).trace);

        // User `unique type Handle` keeps Class::Unique, and `Result[AppError, Handle]` is Unique too.
        let uniq_src = "unique type Handle { b: Bytes }\nimpl Error for AppError { code: \"E\", retryable: false, personal: false }\nenum AppError { Bad }\nfn mk(): Result[AppError, Handle] { Ok(Handle { b: bytes_new(4) }) }\nfn take(r: Result[AppError, Handle]): Int { match r { Ok(h) => bytes_len(h.b), Err(_) => 0 } }\npub fn main() { print(take(mk())); }\n";
        let (prog4, m4) = lower_ok(uniq_src);
        let mk4 = m4.fns.iter().find(|f| f.name == "mk").expect("mk");
        assert_eq!(crate::mir_verify::verify(&m4), Vec::<String>::new());
        assert_eq!(class_of(&mk4.facts.ret, &Ctx::new(&prog4)), Class::Unique);
        let mir4 = crate::interp::run_mir(&prog4, &m4, None, Vec::new());
        assert!(mir4.error.is_none(), "MIR exec failed: {:?}", mir4.error);
        assert_eq!(mir4.trace, crate::interp::run(&prog4).trace);
    }
}
