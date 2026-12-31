//! Text form of the MIR (`caiman-proto --emit-mir`). One function per paragraph: a header with the facts, the locals
//! with their type and ownership class, then the blocks. Operands read `copy _3`, `move _3` or a constant; a `drop` is
//! the end of a local's scope; `call`, `suspend` and `return` end a block.

use crate::mir::*;
use std::fmt::Write;

fn op(o: &Operand) -> String {
    match o {
        Operand::Copy(l) => format!("copy _{}", l),
        Operand::Move(l) => format!("move _{}", l),
        Operand::Const(Const::Int(n)) => n.to_string(),
        Operand::Const(Const::Float(x)) => crate::interp::float_text(*x),
        Operand::Const(Const::Str(s)) => format!("{:?}", s),
        Operand::Const(Const::Bool(b)) => b.to_string(),
        Operand::Const(Const::Unit) => "()".to_string(),
    }
}

fn ops(os: &[Operand]) -> String {
    os.iter().map(op).collect::<Vec<_>>().join(", ")
}

fn rv(r: &Rvalue) -> String {
    match r {
        Rvalue::Use(o) => op(o),
        Rvalue::Bin { op: b, ty, l, r, checked } => format!("{:?}.{:?}{}({}, {})", b, ty, if *checked { "" } else { ".unchecked" }, op(l), op(r)),
        Rvalue::Neg(ty, o, checked) => format!("Neg.{:?}{}({})", ty, if *checked { "" } else { ".unchecked" }, op(o)),
        Rvalue::Not(o) => format!("Not({})", op(o)),
        Rvalue::BitNot(ty, o) => format!("BitNot.{:?}({})", ty, op(o)),
        Rvalue::Field(o, n) => format!("field {}.{}", op(o), n),
        Rvalue::CellGet(o) => format!("cell_get {}", op(o)),
        Rvalue::Record { name, fields } => {
            let fs: Vec<String> = fields.iter().map(|(n, o)| format!("{}: {}", n, op(o))).collect();
            format!("{} {{ {} }}", name, fs.join(", "))
        }
        Rvalue::Variant { ty, name, args } => format!("{}::{}({})", ty, name, ops(args)),
        Rvalue::Payload { of, idx } => format!("payload _{}.{}", of, idx),
        Rvalue::Decode { target, arg, .. } => format!("decode[{}]({})", target, op(arg)),
        Rvalue::NewArena { budget } => match budget {
            Some(b) => format!("new_arena budget {}", op(b)),
            None => "new_arena".to_string(),
        },
        Rvalue::ArenaCharge { arena, value, .. } => format!("arena_charge {} <- {}", op(arena), op(value)),
        Rvalue::Close(o) => format!("close {}", op(o)),
        Rvalue::Static(n) => format!("static {}", n),
        Rvalue::TakeVar(l) => format!("take_var _{}", l),
        Rvalue::WithClose { local, keep } => match keep {
            Some(k) => format!("with_close _{} keep {}", local, op(k)),
            None => format!("with_close _{}", local),
        },
        Rvalue::Invalid(why) => format!("invalid {:?}", why),
        Rvalue::Builtin { name, args, checked } => format!("builtin {}{}({})", name, if *checked { "" } else { ".unchecked" }, ops(args)),
        Rvalue::Spawn { name, args } => format!("spawn {}({})", name, ops(args)),
    }
}

fn stmt(s: &Stmt) -> String {
    match &s.kind {
        StmtKind::Assign(d, r) => format!("_{} = {}", d, rv(r)),
        StmtKind::SetPath { local, path, value } => format!("_{}.{} = {}", local, path.join("."), op(value)),
        StmtKind::Mutate { dest, local, path, name, args, checked } => {
            if path.is_empty() {
                format!("_{} = mutate {}{}(_{}; {})", dest, name, if *checked { "" } else { ".unchecked" }, local, ops(args))
            } else {
                format!("_{} = mutate {}{}(_{}.{}; {})", dest, name, if *checked { "" } else { ".unchecked" }, local, path.join("."), ops(args))
            }
        }
        StmtKind::Check(c) => match c {
            Check::Overflow { op: b, ty, l, r: Some(r) } => format!("check overflow {:?}.{:?}({}, {})", b, ty, op(l), op(r)),
            Check::Overflow { ty, l, r: None, .. } => format!("check overflow Neg.{:?}({})", ty, op(l)),
            Check::Bounds { op: k, buf, idx, n: None } => format!("check bounds {:?}({}, {})", k, op(buf), op(idx)),
            Check::Bounds { op: k, buf, idx, n: Some(n) } => format!("check bounds {:?}({}, {}, {})", k, op(buf), op(idx), op(n)),
        },
        StmtKind::Drop(l) => format!("drop _{}", l),
        StmtKind::ArenaEnd(l) => format!("arena_end _{}", l),
    }
}

fn term(t: &Terminator) -> String {
    match t {
        Terminator::Goto(b) => format!("goto bb{}", b),
        Terminator::Branch { cond, then, els } => format!("branch {} -> bb{}, bb{}", op(cond), then, els),
        Terminator::Switch { scrut, arms } => {
            let a: Vec<String> = arms
                .iter()
                .map(|(k, b)| format!("{} -> bb{}", k.as_deref().unwrap_or("_"), b))
                .collect();
            format!("switch _{} [{}]", scrut, a.join(", "))
        }
        Terminator::Return(o) => format!("return {}", op(o)),
        Terminator::Call { dest, callee, args, target, .. } => format!("_{} = call {}({}) -> bb{}", dest, callee, ops(args), target),
        Terminator::Suspend { kind, dest, callee, args, target } => {
            format!("_{} = suspend[{:?}] {}({}) -> bb{}", dest, kind, callee, ops(args), target)
        }
        Terminator::Unreachable => "unreachable".to_string(),
    }
}

pub fn dump(p: &MirProgram) -> String {
    let mut out = String::new();
    for f in &p.fns {
        let eff = if f.facts.effects.is_empty() { String::new() } else { format!(" with {}", f.facts.effects.join(", ")) };
        let inf = if f.facts.effects_inferred { " (inferred)" } else { "" };
        let _ = writeln!(out, "fn {}({} params): {}{}{}", f.name, f.nparams, f.facts.ret.as_ref().map_or_else(|| "Unit".to_string(), |t| crate::mir_hir::show_ty(t)), eff, inf);
        for (i, l) in f.locals.iter().enumerate() {
            if l.user {
                let _ = writeln!(out, "  let _{}: {} {:?}  // {}", i, crate::mir_hir::show(&l.ty), l.class, l.name);
            }
        }
        for (i, b) in f.blocks.iter().enumerate() {
            let _ = writeln!(out, "  bb{}:", i);
            for s in &b.stmts {
                let _ = writeln!(out, "    {}", stmt(s));
            }
            let _ = writeln!(out, "    {}", term(&b.term));
        }
        out.push('\n');
    }
    out
}
