//! Library-mode `@export`-rooted DCE, constant numeric/byte table `.rodata` lowering,
//! and freestanding synchronous runtime trimming (`B-2487`, Issue #119).
//!
//! Invoked exclusively for `--emit-lib` / `--emit-c-lib` (`lib_mode`); `--emit-c` and
//! `--emit-c-split` remain completely untouched.

use crate::parser::{
    int_site, inst_site, Arm, BinOp, Block, Expr, ExprKind, FnDef, IntTy, Lit, Pat, Program, Stmt, Type,
};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

/// Upper bound on element / byte count for a single constant `.rodata` table.
const MAX_RO_LEN: usize = 1_048_576;
/// Prefix for read-only synthetic `.rodata` accessors.
const RO_FN_PREFIX: &str = "__cm_ro_fn_";
/// Prefix for mutable copy-on-use synthetic `.rodata` accessors.
const RO_MUT_FN_PREFIX: &str = "__cm_ro_mut_fn_";
/// Cooperative deadline for compile-time evaluation of pure loop/helper builders.
const CONST_EVAL_TIMEOUT_MS: u64 = 250;

/// Storage kind for a deduplicated `.rodata` C array.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TableKind {
    F64,
    I64,
    I32,
    I16,
    I8,
    U64,
    U32,
    U16,
    U8,
    Bytes,
}

impl TableKind {
    fn c_elem_ty(self) -> &'static str {
        match self {
            TableKind::F64 => "double",
            TableKind::I64 => "int64_t",
            TableKind::I32 => "int32_t",
            TableKind::I16 => "int16_t",
            TableKind::I8 => "int8_t",
            TableKind::U64 => "uint64_t",
            TableKind::U32 => "uint32_t",
            TableKind::U16 => "uint16_t",
            TableKind::U8 | TableKind::Bytes => "uint8_t",
        }
    }

    fn sym_prefix(self) -> &'static str {
        match self {
            TableKind::F64 => "__cm_ro_f64_",
            TableKind::I64 => "__cm_ro_i64_",
            TableKind::I32 => "__cm_ro_i32_",
            TableKind::I16 => "__cm_ro_i16_",
            TableKind::I8 => "__cm_ro_i8_",
            TableKind::U64 => "__cm_ro_u64_",
            TableKind::U32 => "__cm_ro_u32_",
            TableKind::U16 => "__cm_ro_u16_",
            TableKind::U8 | TableKind::Bytes => "__cm_ro_u8_",
        }
    }
}

/// Exact Caiman element / container type of a constant table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum TableElem {
    Float,
    Int(IntTy),
    Bytes,
}

impl TableElem {
    fn kind(self) -> TableKind {
        match self {
            TableElem::Float => TableKind::F64,
            TableElem::Int(IntTy::Int | IntTy::Int64) => TableKind::I64,
            TableElem::Int(IntTy::Int32) => TableKind::I32,
            TableElem::Int(IntTy::Int16) => TableKind::I16,
            TableElem::Int(IntTy::Int8) => TableKind::I8,
            TableElem::Int(IntTy::UInt64) => TableKind::U64,
            TableElem::Int(IntTy::UInt32) => TableKind::U32,
            TableElem::Int(IntTy::UInt16) => TableKind::U16,
            TableElem::Int(IntTy::UInt8) => TableKind::U8,
            TableElem::Int(IntTy::Float) => TableKind::F64,
            TableElem::Bytes => TableKind::Bytes,
        }
    }

    fn caiman_ret_type(self) -> Type {
        let mk = |name: &str, args: Vec<Type>| Type {
            name: name.to_string(),
            args,
            source: None,
            region: None,
        };
        match self {
            TableElem::Bytes => mk("Bytes", Vec::new()),
            TableElem::Float | TableElem::Int(IntTy::Float) => mk("Vec", vec![mk("Float", Vec::new())]),
            TableElem::Int(ity) => {
                let n = match ity {
                    IntTy::Int => "Int",
                    IntTy::Int8 => "Int8",
                    IntTy::Int16 => "Int16",
                    IntTy::Int32 => "Int32",
                    IntTy::Int64 => "Int64",
                    IntTy::UInt8 => "UInt8",
                    IntTy::UInt16 => "UInt16",
                    IntTy::UInt32 => "UInt32",
                    IntTy::UInt64 => "UInt64",
                    IntTy::Float => "Float",
                };
                mk("Vec", vec![mk(n, Vec::new())])
            }
        }
    }

    /// Minimal concrete-typed dummy body so `checker`, `mir_lower`, and `mir_verify` accept the synthetic fn cleanly.
    fn dummy_body(self) -> Block {
        let tail = match self {
            TableElem::Bytes => Expr {
                line: 0,
                kind: ExprKind::Call {
                    name: "bytes_new".to_string(),
                    args: vec![Expr { line: 0, kind: ExprKind::Int(0, int_site()) }],
                    inst: inst_site(),
                },
            },
            TableElem::Float | TableElem::Int(IntTy::Float) => Expr {
                line: 0,
                kind: ExprKind::VecLit(vec![Expr { line: 0, kind: ExprKind::Float(0.0) }]),
            },
            TableElem::Int(ity) => {
                let site = int_site();
                *site.borrow_mut() = ity;
                Expr {
                    line: 0,
                    kind: ExprKind::VecLit(vec![Expr { line: 0, kind: ExprKind::Int(0, site) }]),
                }
            }
        };
        Block { stmts: Vec::new(), tail: Some(Box::new(tail)) }
    }
}

/// Decoded, host-endian-independent constant table payload.
#[derive(Debug, Clone)]
enum TableData {
    F64(Vec<u64>),
    I64(Vec<i64>),
    I32(Vec<i32>),
    I16(Vec<i16>),
    I8(Vec<i8>),
    U64(Vec<u64>),
    U32(Vec<u32>),
    U16(Vec<u16>),
    U8(Vec<u8>),
    Bytes(Vec<u8>),
}

impl TableData {
    fn kind(&self) -> TableKind {
        match self {
            TableData::F64(_) => TableKind::F64,
            TableData::I64(_) => TableKind::I64,
            TableData::I32(_) => TableKind::I32,
            TableData::I16(_) => TableKind::I16,
            TableData::I8(_) => TableKind::I8,
            TableData::U64(_) => TableKind::U64,
            TableData::U32(_) => TableKind::U32,
            TableData::U16(_) => TableKind::U16,
            TableData::U8(_) => TableKind::U8,
            TableData::Bytes(_) => TableKind::Bytes,
        }
    }

    fn len(&self) -> usize {
        match self {
            TableData::F64(v) => v.len(),
            TableData::I64(v) => v.len(),
            TableData::I32(v) => v.len(),
            TableData::I16(v) => v.len(),
            TableData::I8(v) => v.len(),
            TableData::U64(v) => v.len(),
            TableData::U32(v) => v.len(),
            TableData::U16(v) => v.len(),
            TableData::U8(v) => v.len(),
            TableData::Bytes(v) => v.len(),
        }
    }

    /// True iff EVERY raw bit is 0. Note: `-0.0` has bits `0x8000_0000_0000_0000 != 0` so it returns `false`.
    fn is_all_zero(&self) -> bool {
        match self {
            TableData::F64(v) => v.iter().all(|&b| b == 0),
            TableData::I64(v) => v.iter().all(|&x| x == 0),
            TableData::I32(v) => v.iter().all(|&x| x == 0),
            TableData::I16(v) => v.iter().all(|&x| x == 0),
            TableData::I8(v) => v.iter().all(|&x| x == 0),
            TableData::U64(v) => v.iter().all(|&x| x == 0),
            TableData::U32(v) => v.iter().all(|&x| x == 0),
            TableData::U16(v) => v.iter().all(|&x| x == 0),
            TableData::U8(v) | TableData::Bytes(v) => v.iter().all(|&x| x == 0),
        }
    }

    fn dedup_key(&self) -> (TableKind, Vec<u8>) {
        let mut raw = Vec::new();
        match self {
            TableData::F64(v) => {
                raw.reserve(v.len() * 8);
                for &b in v {
                    raw.extend_from_slice(&b.to_le_bytes());
                }
            }
            TableData::I64(v) => {
                raw.reserve(v.len() * 8);
                for &x in v {
                    raw.extend_from_slice(&x.to_le_bytes());
                }
            }
            TableData::I32(v) => {
                raw.reserve(v.len() * 4);
                for &x in v {
                    raw.extend_from_slice(&x.to_le_bytes());
                }
            }
            TableData::I16(v) => {
                raw.reserve(v.len() * 2);
                for &x in v {
                    raw.extend_from_slice(&x.to_le_bytes());
                }
            }
            TableData::I8(v) => {
                raw.reserve(v.len());
                for &x in v {
                    raw.push(x as u8);
                }
            }
            TableData::U64(v) => {
                raw.reserve(v.len() * 8);
                for &x in v {
                    raw.extend_from_slice(&x.to_le_bytes());
                }
            }
            TableData::U32(v) => {
                raw.reserve(v.len() * 4);
                for &x in v {
                    raw.extend_from_slice(&x.to_le_bytes());
                }
            }
            TableData::U16(v) => {
                raw.reserve(v.len() * 2);
                for &x in v {
                    raw.extend_from_slice(&x.to_le_bytes());
                }
            }
            TableData::U8(v) | TableData::Bytes(v) => {
                raw.extend_from_slice(v);
            }
        }
        (self.kind(), raw)
    }

    fn emit_c_decl(&self, sym: &str, used_p4: &mut bool) -> String {
        let k = self.kind();
        let cty = k.c_elem_ty();
        let len = self.len();
        let mut out = String::new();
        if k == TableKind::Bytes {
            out.push_str(&format!("static const uint8_t {}[64 + {}] CM_RO_BYTES_KEEP = ", sym, len));
            if self.is_all_zero() {
                out.push_str("{0};\n");
                return out;
            }
            let TableData::Bytes(v) = self else { unreachable!() };
            out.push_str("{[64]=");
            for (i, &b) in v.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                    if i % 24 == 0 {
                        out.push('\n');
                    }
                }
                out.push_str(&format!("{}", b));
            }
            out.push_str("};\n");
            return out;
        }
        out.push_str(&format!("static const {} {}[{}] CM_RO_KEEP = ", cty, sym, len));
        if self.is_all_zero() {
            out.push_str("{0};\n");
            return out;
        }
        out.push('{');
        match self {
            TableData::F64(v) => {
                for (i, &bits) in v.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                        if i % 12 == 0 {
                            out.push('\n');
                        }
                    }
                    out.push_str(&fmt_f64_c11(bits));
                }
            }
            TableData::I64(v) => {
                for (i, &x) in v.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                        if i % 12 == 0 {
                            out.push('\n');
                        }
                    }
                    out.push_str(&fmt_i64_c11(x, used_p4));
                }
            }
            TableData::I32(v) => {
                for (i, &x) in v.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                        if i % 16 == 0 {
                            out.push('\n');
                        }
                    }
                    if x == i32::MIN {
                        out.push_str("(-2147483647 - 1)");
                    } else {
                        out.push_str(&format!("{}", x));
                    }
                }
            }
            TableData::I16(v) => {
                for (i, &x) in v.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                        if i % 20 == 0 {
                            out.push('\n');
                        }
                    }
                    out.push_str(&format!("{}", x));
                }
            }
            TableData::I8(v) => {
                for (i, &x) in v.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                        if i % 24 == 0 {
                            out.push('\n');
                        }
                    }
                    out.push_str(&format!("{}", x));
                }
            }
            TableData::U64(v) => {
                for (i, &x) in v.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                        if i % 12 == 0 {
                            out.push('\n');
                        }
                    }
                    let dec = format!("{}ULL", x);
                    let hex = format!("0x{:x}ULL", x);
                    out.push_str(if hex.len() < dec.len() { &hex } else { &dec });
                }
            }
            TableData::U32(v) => {
                for (i, &x) in v.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                        if i % 16 == 0 {
                            out.push('\n');
                        }
                    }
                    out.push_str(&format!("{}u", x));
                }
            }
            TableData::U16(v) => {
                for (i, &x) in v.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                        if i % 20 == 0 {
                            out.push('\n');
                        }
                    }
                    out.push_str(&format!("{}", x));
                }
            }
            TableData::U8(v) => {
                for (i, &x) in v.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                        if i % 24 == 0 {
                            out.push('\n');
                        }
                    }
                    out.push_str(&format!("{}", x));
                }
            }
            TableData::Bytes(_) => unreachable!(),
        }
        out.push_str("};\n");
        out
    }
}

/// Lossless IEEE-754 double formatter for C11 `.rodata` initializers.
fn fmt_f64_c11(bits: u64) -> String {
    if bits == 0x0000_0000_0000_0000 {
        return "0.0".to_string();
    }
    if bits == 0x8000_0000_0000_0000 {
        return "-0.0".to_string();
    }
    let x = f64::from_bits(bits);
    if x.is_nan() {
        return "__builtin_nan(\"\")".to_string();
    }
    if x.is_infinite() {
        return if (bits >> 63) != 0 {
            "(-__builtin_huge_val())".to_string()
        } else {
            "__builtin_huge_val()".to_string()
        };
    }
    let sign = if (bits >> 63) != 0 { "-" } else { "" };
    let exp_bits = ((bits >> 52) & 0x7ff) as i32;
    let frac = bits & 0x000f_ffff_ffff_ffff;
    let hex = if exp_bits == 0 {
        let raw = format!("{:013x}", frac);
        let trimmed = raw.trim_end_matches('0');
        format!("{}0x0.{}p-1022", sign, trimmed)
    } else {
        let exp = exp_bits - 1023;
        if frac == 0 {
            format!("{}0x1p{}", sign, exp)
        } else {
            let raw = format!("{:013x}", frac);
            let trimmed = raw.trim_end_matches('0');
            format!("{}0x1.{}p{}", sign, trimmed, exp)
        }
    };
    let dec = format!("{:?}", x);
    if (dec.contains('.') || dec.contains('e') || dec.contains('E'))
        && dec.len() < hex.len()
        && dec.parse::<f64>().ok().map(f64::to_bits) == Some(bits)
    {
        dec
    } else {
        hex
    }
}

/// Lossless signed 64-bit integer formatter for C11 `.rodata` initializers.
/// Picks the shortest among unsuffixed decimal, unsuffixed signed hex, and 4x16-bit packed macro `P(a,b,c,d)`.
/// Sets `*used_p4 = true` when `P(...)` is chosen so the caller wraps the array block with `#define P ... #undef P`.
fn fmt_i64_c11(v: i64, used_p4: &mut bool) -> String {
    if v == i64::MIN {
        return "(-9223372036854775807LL - 1)".to_string();
    }
    let dec = format!("{}", v);
    let mut best = if v >= 0 {
        let hex = format!("0x{:x}", v);
        if hex.len() < dec.len() { hex } else { dec }
    } else {
        let hex = format!("-0x{:x}", -v);
        if hex.len() < dec.len() { hex } else { dec }
    };
    let u = v as u64;
    let a = (u & 0xffff) as u16 as i16;
    let b = ((u >> 16) & 0xffff) as u16 as i16;
    let c = ((u >> 32) & 0xffff) as u16 as i16;
    let d = ((u >> 48) & 0xffff) as u16 as i16;
    if a > i16::MIN && b > i16::MIN && c > i16::MIN && d > i16::MIN {
        let p4 = format!("P({},{},{},{})", a, b, c, d);
        if p4.len() < best.len() {
            *used_p4 = true;
            best = p4;
        }
    }
    best
}

/// Canonical IEEE-754 bits matching `interp.rs` (`0x7ff8_0000_0000_0000` for any NaN).
fn canonical_f64_bits(x: f64) -> u64 {
    if x.is_nan() {
        0x7ff8_0000_0000_0000u64
    } else {
        x.to_bits()
    }
}

/// Specification passed to `cgen.rs` for one synthetic `.rodata` accessor function.
#[derive(Debug, Clone)]
pub struct RoFnSpec {
    pub array_sym: Option<String>,
    pub c_elem_ty: &'static str,
    pub is_bytes: bool,
    pub is_mut: bool,
    pub all_zero: bool,
    pub len: usize,
    pub bytes_cap: usize,
}

#[derive(Debug, Clone)]
struct EmittedTable {
    sym: String,
    data: TableData,
}

/// Active `.rodata` emission plan for the current `emit_lib_one` call.
#[derive(Debug, Clone, Default)]
pub struct RoPlan {
    tables: Vec<EmittedTable>,
    fns: HashMap<String, RoFnSpec>,
}

thread_local! {
    static ACTIVE_PLAN: RefCell<RoPlan> = RefCell::new(RoPlan::default());
}

/// RAII guard restoring the previous thread-local `RoPlan` on drop.
pub struct PlanGuard {
    prev: RoPlan,
}

impl Drop for PlanGuard {
    fn drop(&mut self) {
        let prev = std::mem::take(&mut self.prev);
        ACTIVE_PLAN.with(|p| *p.borrow_mut() = prev);
    }
}

pub fn install_plan(plan: RoPlan) -> PlanGuard {
    let prev = ACTIVE_PLAN.with(|p| std::mem::replace(&mut *p.borrow_mut(), plan));
    PlanGuard { prev }
}

pub fn is_ro_synthetic_fn(name: &str) -> bool {
    (name.starts_with(RO_FN_PREFIX) || name.starts_with(RO_MUT_FN_PREFIX))
        && ACTIVE_PLAN.with(|p| p.borrow().fns.contains_key(name))
}

pub fn ro_fn_spec(name: &str) -> Option<RoFnSpec> {
    if !name.starts_with(RO_FN_PREFIX) && !name.starts_with(RO_MUT_FN_PREFIX) {
        return None;
    }
    ACTIVE_PLAN.with(|p| p.borrow().fns.get(name).cloned())
}

/// Emits the C11 file-scope `static const` `.rodata` arrays and `cm_is_rodata_ptr(const void* p)`.
pub fn emit_cgen_preamble() -> String {
    ACTIVE_PLAN.with(|p| emit_plan_preamble(&p.borrow()))
}

fn emit_plan_preamble(plan: &RoPlan) -> String {
    let mut out = String::new();
    if !plan.tables.is_empty() {
        out.push_str(
            "#ifndef CM_RO_KEEP\n\
             #if defined(__GNUC__) || defined(__clang__)\n\
             #define CM_RO_KEEP __attribute__((used))\n\
             #define CM_RO_BYTES_KEEP __attribute__((aligned(16), used))\n\
             #else\n\
             #define CM_RO_KEEP\n\
             #define CM_RO_BYTES_KEEP\n\
             #endif\n\
             #endif\n",
        );
        let mut used_p4 = false;
        let mut decls = String::new();
        for t in &plan.tables {
            decls.push_str(&t.data.emit_c_decl(&t.sym, &mut used_p4));
        }
        if used_p4 {
            out.push_str("#define P(a,b,c,d) ((int64_t)((uint64_t)(uint16_t)(a)|((uint64_t)(uint16_t)(b)<<16)|((uint64_t)(uint16_t)(c)<<32)|((uint64_t)(uint16_t)(d)<<48)))\n");
            out.push_str(&decls);
            out.push_str("#undef P\n");
        } else {
            out.push_str(&decls);
        }
    }
    if plan.tables.is_empty() {
        out.push_str("static inline int cm_is_rodata_ptr(const void* p) { (void)p; return 0; }\n");
    } else {
        let qual = if plan.tables.len() <= 32 {
            "static inline"
        } else {
            "static __attribute__((unused))"
        };
        out.push_str(&format!("{} int cm_is_rodata_ptr(const void* p) {{\n", qual));
        out.push_str("    if (p == NULL) return 0;\n");
        let mut has_bytes = false;
        for t in &plan.tables {
            if t.data.kind() == TableKind::Bytes {
                has_bytes = true;
                break;
            }
        }
        if has_bytes {
            out.push_str("    uintptr_t u = (uintptr_t)p;\n");
        }
        for t in &plan.tables {
            if t.data.kind() == TableKind::Bytes {
                out.push_str(&format!(
                    "    if (u >= (uintptr_t)({s} + 64) && u <= (uintptr_t)({s} + 64 + {n})) return 1;\n",
                    s = t.sym,
                    n = t.data.len()
                ));
            } else {
                out.push_str(&format!("    if (p == (const void*){}) return 1;\n", t.sym));
            }
        }
        out.push_str("    return 0;\n}\n");
    }
    out
}

// ================================================================================================
// 1. `@export`-Rooted Transitive Reachability DCE
// ================================================================================================

/// Computes exact transitive closure from `@export` functions only.
/// Returns `None` if there are no `@export` functions (so `cgen::emit_lib_with` emits its standard error)
/// or if nothing is pruned.
pub fn prune_export_reachable(prog: &Program) -> Option<Program> {
    if !prog.fns.iter().any(|f| f.export_attr().is_some()) {
        return None;
    }

    let fn_idx: HashMap<&str, usize> = prog.fns.iter().enumerate().map(|(i, f)| (f.name.as_str(), i)).collect();
    let struct_idx: HashMap<&str, usize> = prog.structs.iter().enumerate().map(|(i, s)| (s.name.as_str(), i)).collect();
    let enum_idx: HashMap<&str, usize> = prog.enums.iter().enumerate().map(|(i, e)| (e.name.as_str(), i)).collect();
    let static_idx: HashMap<&str, usize> = prog.statics.iter().enumerate().map(|(i, s)| (s.name.as_str(), i)).collect();
    let reg_idx: HashMap<&str, usize> = prog.registries.iter().enumerate().map(|(i, r)| (r.name.as_str(), i)).collect();

    struct Reach<'a> {
        prog: &'a Program,
        fn_idx: &'a HashMap<&'a str, usize>,
        struct_idx: &'a HashMap<&'a str, usize>,
        enum_idx: &'a HashMap<&'a str, usize>,
        static_idx: &'a HashMap<&'a str, usize>,
        reg_idx: &'a HashMap<&'a str, usize>,
        keep_fn: Vec<bool>,
        work_fn: Vec<usize>,
        keep_types: HashSet<String>,
        work_types: Vec<String>,
        keep_statics: HashSet<String>,
        called_methods: HashSet<String>,
        dyn_traits: HashSet<String>,
        keep_regs: HashSet<String>,
    }

    impl<'a> Reach<'a> {
        fn mark_fn(&mut self, i: usize) {
            if !self.keep_fn[i] {
                self.keep_fn[i] = true;
                self.work_fn.push(i);
            }
        }

        fn mark_fn_name(&mut self, name: &str) {
            if let Some(&i) = self.fn_idx.get(name) {
                self.mark_fn(i);
            }
        }

        fn mark_type_name(&mut self, name: &str) {
            if let Some(tr) = name.strip_suffix("$dyn") {
                self.dyn_traits.insert(tr.to_string());
            }
            if self.keep_types.insert(name.to_string()) {
                self.work_types.push(name.to_string());
            }
        }

        fn mark_type(&mut self, t: &Type) {
            if t.name == "dyn" && t.args.len() == 1 {
                let tr = &t.args[0].name;
                self.dyn_traits.insert(tr.clone());
                self.mark_type_name(&format!("{}$dyn", tr));
            }
            self.mark_type_name(&t.name);
            for a in &t.args {
                self.mark_type(a);
            }
        }

        fn walk_pat(&mut self, p: &Pat) {
            match p {
                Pat::Wild | Pat::Bind(_) | Pat::Lit(..) => {}
                Pat::Variant { ty, .. } => self.mark_type_name(ty),
                Pat::Or(ps) => {
                    for sub in ps {
                        self.walk_pat(sub);
                    }
                }
                Pat::Nest { ty, subs, .. } => {
                    self.mark_type_name(ty);
                    for sub in subs {
                        self.walk_pat(sub);
                    }
                }
            }
        }

        fn walk_block(&mut self, b: &Block, shadowed: &HashSet<String>) {
            let mut sh = shadowed.clone();
            for st in &b.stmts {
                match st {
                    Stmt::Let { ty, value, .. } | Stmt::Var { ty, value, .. } => {
                        if let Some(t) = ty {
                            self.mark_type(t);
                        }
                        self.walk_expr(value, &sh);
                    }
                    Stmt::LetFields { ty, value, .. } => {
                        self.mark_type_name(ty);
                        self.walk_expr(value, &sh);
                    }
                    Stmt::IndexAssign { index, value, .. } => {
                        self.walk_expr(index, &sh);
                        self.walk_expr(value, &sh);
                    }
                    Stmt::LetPair { value, .. }
                    | Stmt::SetVar { value, .. }
                    | Stmt::Assign { value, .. }
                    | Stmt::Expr(value)
                    | Stmt::Discard(value)
                    | Stmt::Return(value, _) => self.walk_expr(value, &sh),
                    Stmt::While { cond, body, .. } => {
                        self.walk_expr(cond, &sh);
                        self.walk_block(body, &sh);
                    }
                    Stmt::Break(_) | Stmt::Continue(_) => {}
                }
                insert_stmt_binders(st, &mut sh);
            }
            if let Some(t) = &b.tail {
                self.walk_expr(t, &sh);
            }
        }

        fn walk_expr(&mut self, e: &Expr, shadowed: &HashSet<String>) {
            match &e.kind {
                ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) => {}
                ExprKind::Var(n) => {
                    if !shadowed.contains(n.as_str()) {
                        if let Some(&si) = self.static_idx.get(n.as_str()) {
                            if self.keep_statics.insert(n.clone()) {
                                let st_ty = self.prog.statics[si].ty.clone();
                                self.mark_type(&st_ty);
                            }
                        }
                    }
                }
                ExprKind::Call { name, args, inst } => {
                    // In Caiman, `ExprKind::Call` and `race`/`retry` targets resolve in the
                    // function namespace, never shadowed by local value bindings (`let`/`var`/params).
                    match name.as_str() {
                        "race" => {
                            self.mark_fn_name(name);
                            for a in args {
                                if let ExprKind::Var(fn_name) = &a.kind {
                                    self.mark_fn_name(fn_name);
                                }
                            }
                        }
                        "retry" => {
                            self.mark_fn_name(name);
                            if let Some(Expr { kind: ExprKind::Var(fn_name), .. }) = args.first() {
                                self.mark_fn_name(fn_name);
                            }
                        }
                        _ => {
                            self.mark_fn_name(name);
                            if let Some(rname) = name.strip_suffix("$call") {
                                if let Some(&ri) = self.reg_idx.get(rname) {
                                    if self.keep_regs.insert(rname.to_string()) {
                                        let reg = &self.prog.registries[ri];
                                        let key_ty = reg.key.clone();
                                        let ret_ty = reg.ret.clone();
                                        let param_tys = reg.params.clone();
                                        let entries: Vec<String> = reg.entries.iter().map(|(_, f, _)| f.clone()).collect();
                                        self.mark_type(&key_ty);
                                        self.mark_type(&ret_ty);
                                        for pt in &param_tys {
                                            self.mark_type(pt);
                                        }
                                        for ef in &entries {
                                            self.mark_fn_name(ef);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if let Some(ts) = inst.borrow().as_ref() {
                        for t in ts {
                            self.mark_type(t);
                        }
                    }
                    for a in args {
                        self.walk_expr(a, shadowed);
                    }
                }
                ExprKind::Spawn { name, args } => {
                    self.mark_fn_name(name);
                    for a in args {
                        self.walk_expr(a, shadowed);
                    }
                }
                ExprKind::Binary { lhs, rhs, .. } | ExprKind::Index { base: lhs, index: rhs } => {
                    self.walk_expr(lhs, shadowed);
                    self.walk_expr(rhs, shadowed);
                }
                ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Field { base: x, .. } => {
                    self.walk_expr(x, shadowed);
                }
                ExprKind::Try(x, conv) => {
                    if let Some(c) = conv.borrow().as_deref() {
                        self.mark_fn_name(c);
                    }
                    self.walk_expr(x, shadowed);
                }
                ExprKind::If { cond, then, els } => {
                    self.walk_expr(cond, shadowed);
                    self.walk_block(then, shadowed);
                    if let Some(b) = els {
                        self.walk_block(b, shadowed);
                    }
                }
                ExprKind::Block(b) | ExprKind::TryBlock(b) => self.walk_block(b, shadowed),
                ExprKind::Arena { name, budget, block } => {
                    if let Some(b) = budget {
                        self.walk_expr(b, shadowed);
                    }
                    let mut sh = shadowed.clone();
                    sh.insert(name.clone());
                    self.walk_block(block, &sh);
                }
                ExprKind::With { name, value, body, conv } => {
                    if let Some(c) = conv.borrow().as_deref() {
                        self.mark_fn_name(c);
                    }
                    self.walk_expr(value, shadowed);
                    let mut sh = shadowed.clone();
                    sh.insert(name.clone());
                    self.walk_block(body, &sh);
                }
                ExprKind::StructLit { name, fields } => {
                    self.mark_type_name(name);
                    for (_, v) in fields {
                        self.walk_expr(v, shadowed);
                    }
                }
                ExprKind::NewIn { ty, fields, .. } => {
                    self.mark_type_name(ty);
                    for (_, v) in fields {
                        self.walk_expr(v, shadowed);
                    }
                }
                ExprKind::Decode { target, arg } => {
                    self.mark_type(target);
                    self.walk_expr(arg, shadowed);
                }
                ExprKind::Method { recv, name, args, site } => {
                    self.called_methods.insert(name.clone());
                    if let Some(target) = site.borrow().as_deref() {
                        self.mark_fn_name(target);
                    }
                    self.walk_expr(recv, shadowed);
                    for a in args {
                        self.walk_expr(a, shadowed);
                    }
                }
                ExprKind::Variant { ty, args, .. } => {
                    self.mark_type_name(ty);
                    for a in args {
                        self.walk_expr(a, shadowed);
                    }
                }
                ExprKind::StaticCall { ty, name, args, site } => {
                    self.mark_type_name(ty);
                    self.called_methods.insert(name.clone());
                    if let Some(target) = site.borrow().as_deref() {
                        self.mark_fn_name(target);
                    }
                    for a in args {
                        self.walk_expr(a, shadowed);
                    }
                }
                ExprKind::Match { scrut, arms } => {
                    self.walk_expr(scrut, shadowed);
                    for arm in arms {
                        self.walk_pat(&arm.pat);
                        let mut sh = shadowed.clone();
                        insert_pat_binders(&arm.pat, &mut sh);
                        self.walk_expr(&arm.body, &sh);
                    }
                }
                ExprKind::Is { scrut, pat, .. } => {
                    self.walk_expr(scrut, shadowed);
                    self.walk_pat(pat);
                }
                ExprKind::VecLit(elems) => {
                    for a in elems {
                        self.walk_expr(a, shadowed);
                    }
                }
                ExprKind::Select { arms, .. } => {
                    for arm in arms {
                        let mut sh = shadowed.clone();
                        match &arm.kind {
                            crate::parser::SelectArmKind::Recv { bind, chan } => {
                                self.walk_expr(chan, shadowed);
                                sh.insert(bind.clone());
                            }
                            crate::parser::SelectArmKind::CtxDone { bind, ctx } => {
                                self.walk_expr(ctx, shadowed);
                                sh.insert(bind.clone());
                            }
                            crate::parser::SelectArmKind::Send { chan, val } => {
                                self.walk_expr(chan, shadowed);
                                self.walk_expr(val, shadowed);
                            }
                            crate::parser::SelectArmKind::After(ms) => {
                                self.walk_expr(ms, shadowed);
                            }
                            crate::parser::SelectArmKind::Default => {}
                        }
                        self.walk_expr(&arm.body, &sh);
                    }
                }
            }
        }
    }

    let mut r = Reach {
        prog,
        fn_idx: &fn_idx,
        struct_idx: &struct_idx,
        enum_idx: &enum_idx,
        static_idx: &static_idx,
        reg_idx: &reg_idx,
        keep_fn: vec![false; prog.fns.len()],
        work_fn: Vec::new(),
        keep_types: HashSet::new(),
        work_types: Vec::new(),
        keep_statics: HashSet::new(),
        called_methods: HashSet::new(),
        dyn_traits: HashSet::new(),
        keep_regs: HashSet::new(),
    };

    for (i, f) in prog.fns.iter().enumerate() {
        if f.export_attr().is_some() {
            r.mark_fn(i);
        }
    }

    loop {
        while let Some(fi) = r.work_fn.pop() {
            let f = &prog.fns[fi];
            for p in &f.params {
                r.mark_type(&p.ty);
            }
            if let Some(ret) = &f.ret {
                r.mark_type(ret);
            }
            let fn_sh: HashSet<String> = f.params.iter().map(|p| p.name.clone()).collect();
            r.walk_block(&f.body, &fn_sh);
        }
        while let Some(tn) = r.work_types.pop() {
            if let Some(&si) = r.struct_idx.get(tn.as_str()) {
                let s = &prog.structs[si];
                for (_, ft) in &s.fields {
                    r.mark_type(ft);
                }
                if let Some(c) = &s.closes {
                    r.mark_type_name(c);
                }
                // Only seed `on_unwind` hooks for REACHABLE structs/resources!
                if let Some(u) = &s.unwind {
                    r.mark_fn_name(&u.fn_name);
                }
            }
            if let Some(&ei) = r.enum_idx.get(tn.as_str()) {
                let e = &prog.enums[ei];
                for (_, vts) in &e.variants {
                    for vt in vts {
                        r.mark_type(vt);
                    }
                }
            }
        }
        let mut added = false;
        for ti in &prog.trait_impls {
            let dyn_used = r.dyn_traits.contains(&ti.trait_name);
            if dyn_used && !r.keep_types.contains(&ti.type_name) {
                r.mark_type_name(&ti.type_name);
                added = true;
            }
            if r.keep_types.contains(&ti.type_name) {
                for m in &ti.methods {
                    if dyn_used || r.called_methods.contains(m) {
                        let full = format!("{}::{}[{}]", ti.trait_name, m, ti.type_name);
                        if let Some(&j) = fn_idx.get(full.as_str()) {
                            if !r.keep_fn[j] {
                                r.mark_fn(j);
                                added = true;
                            }
                        }
                    }
                }
            }
        }
        if !added && r.work_fn.is_empty() && r.work_types.is_empty() {
            break;
        }
    }

    let kept_fn_names: HashSet<&str> = prog
        .fns
        .iter()
        .enumerate()
        .filter(|(i, _)| r.keep_fn[*i])
        .map(|(_, f)| f.name.as_str())
        .collect();

    let builtin_err_ty = |n: &str| {
        matches!(
            n,
            "Int" | "Bool" | "Str" | "String" | "Unit" | "DecodeError" | "IoError" | "ConvertError" | "Full"
        )
    };

    let all_fns = r.keep_fn.iter().all(|&k| k);
    let all_structs = prog.structs.iter().all(|s| r.keep_types.contains(&s.name));
    let all_enums = prog.enums.iter().all(|e| r.keep_types.contains(&e.name));
    let all_statics = prog.statics.iter().all(|s| r.keep_statics.contains(&s.name));
    let all_impls = prog.impls.iter().all(|im| builtin_err_ty(&im.type_name) || r.keep_types.contains(&im.type_name));
    let all_converts = prog.converts.iter().all(|c| {
        let name = format!("convert[{},{}]", c.from, c.to);
        kept_fn_names.contains(name.as_str())
    });
    let all_trait_impls = prog.trait_impls.iter().all(|ti| {
        r.keep_types.contains(&ti.type_name)
            && (r.dyn_traits.contains(&ti.trait_name)
                || ti.methods.iter().any(|m| {
                    let full = format!("{}::{}[{}]", ti.trait_name, m, ti.type_name);
                    kept_fn_names.contains(full.as_str())
                }))
    });
    let all_regs = prog.registries.iter().all(|rg| r.keep_regs.contains(&rg.name));
    let no_extra_items = prog.tests.is_empty() && prog.examples.is_empty() && prog.benches.is_empty();

    if all_fns
        && all_structs
        && all_enums
        && all_statics
        && all_impls
        && all_converts
        && all_trait_impls
        && all_regs
        && no_extra_items
    {
        return None;
    }

    let mut out = prog.clone();
    let mut it = r.keep_fn.into_iter();
    out.fns.retain(|_| it.next().unwrap_or(true));
    out.structs.retain(|s| r.keep_types.contains(&s.name));
    out.enums.retain(|e| r.keep_types.contains(&e.name));
    out.statics.retain(|s| r.keep_statics.contains(&s.name));
    out.impls.retain(|im| builtin_err_ty(&im.type_name) || r.keep_types.contains(&im.type_name));
    out.converts.retain(|c| {
        let name = format!("convert[{},{}]", c.from, c.to);
        kept_fn_names.contains(name.as_str())
    });
    out.trait_impls.retain(|ti| {
        r.keep_types.contains(&ti.type_name)
            && (r.dyn_traits.contains(&ti.trait_name)
                || ti.methods.iter().any(|m| {
                    let full = format!("{}::{}[{}]", ti.trait_name, m, ti.type_name);
                    kept_fn_names.contains(full.as_str())
                }))
    });
    let kept_traits: HashSet<String> = out
        .trait_impls
        .iter()
        .map(|ti| ti.trait_name.clone())
        .chain(r.dyn_traits.into_iter())
        .collect();
    out.traits.retain(|t| kept_traits.contains(&t.name));
    out.registries.retain(|rg| r.keep_regs.contains(&rg.name));
    out.tests.clear();
    out.examples.clear();
    out.benches.clear();
    Some(out)
}

// ================================================================================================
// 2. Constant Scalar & Table Recognition
// ================================================================================================

#[derive(Debug, Clone, Copy)]
enum ConstVal {
    Float(u64),
    Int(i128, IntTy),
    Bool(bool),
}

fn strip_mode<'a>(mut t: &'a Type) -> &'a Type {
    while matches!(t.name.as_str(), "borrow" | "var" | "unique") && t.args.len() == 1 {
        t = &t.args[0];
    }
    t
}

fn int_ty_of_type(t: &Type) -> Option<IntTy> {
    match strip_mode(t).name.as_str() {
        "Int" => Some(IntTy::Int),
        "Int8" => Some(IntTy::Int8),
        "Int16" => Some(IntTy::Int16),
        "Int32" => Some(IntTy::Int32),
        "Int64" => Some(IntTy::Int64),
        "UInt8" => Some(IntTy::UInt8),
        "UInt16" => Some(IntTy::UInt16),
        "UInt32" => Some(IntTy::UInt32),
        "UInt64" => Some(IntTy::UInt64),
        _ => None,
    }
}

fn table_elem_of_type(t: &Type) -> Option<TableElem> {
    let t = strip_mode(t);
    if t.name == "Bytes" && t.args.is_empty() {
        return Some(TableElem::Bytes);
    }
    if t.name == "Vec" && t.args.len() == 1 {
        let inner = strip_mode(&t.args[0]);
        if inner.name == "Float" && inner.args.is_empty() {
            return Some(TableElem::Float);
        }
        if inner.args.is_empty() {
            return int_ty_of_type(inner).map(TableElem::Int);
        }
    }
    None
}

struct ConstCtx<'a> {
    prog: &'a Program,
    fn_map: HashMap<&'a str, &'a FnDef>,
    statics: HashMap<&'a str, ConstVal>,
    static_strs: HashMap<&'a str, String>,
    pure_fns: HashSet<String>,
    interp_cache: RefCell<HashMap<String, Option<(TableData, usize)>>>,
}

impl<'a> ConstCtx<'a> {
    fn new(prog: &'a Program) -> Self {
        let fn_map: HashMap<&'a str, &'a FnDef> = prog.fns.iter().map(|f| (f.name.as_str(), f)).collect();
        let mut statics = HashMap::new();
        let mut static_strs = HashMap::new();
        for st in &prog.statics {
            if st.mutable {
                continue;
            }
            match &st.value {
                Lit::Int(n) => {
                    let ity = int_ty_of_type(&st.ty).unwrap_or(IntTy::Int);
                    statics.insert(st.name.as_str(), ConstVal::Int(*n as i128, ity));
                }
                Lit::Float(x) => {
                    statics.insert(st.name.as_str(), ConstVal::Float(canonical_f64_bits(*x)));
                }
                Lit::Bool(b) => {
                    statics.insert(st.name.as_str(), ConstVal::Bool(*b));
                }
                Lit::Str(s) => {
                    static_strs.insert(st.name.as_str(), s.clone());
                }
            }
        }
        let pure_fns = compute_pure_fns(prog, &fn_map);
        ConstCtx {
            prog,
            fn_map,
            statics,
            static_strs,
            pure_fns,
            interp_cache: RefCell::new(HashMap::new()),
        }
    }

    fn is_user_fn(&self, name: &str) -> bool {
        self.fn_map.contains_key(name)
    }
}

fn is_pure_eval_builtin(name: &str) -> bool {
    matches!(
        name,
        "vec_new"
            | "vec_with_cap"
            | "vec_fill"
            | "vec_len"
            | "vec_push"
            | "vec_pop"
            | "vec_swap"
            | "vec_clear"
            | "vec_set"
            | "bytes_new"
            | "bytes_with_cap"
            | "bytes_cap"
            | "bytes_len"
            | "bytes_get"
            | "bytes_set"
            | "bytes_get_i8"
            | "bytes_get_i16"
            | "bytes_get_i32"
            | "bytes_get_i64"
            | "bytes_get_u16"
            | "bytes_get_u32"
            | "bytes_get_u64"
            | "bytes_put_i16"
            | "bytes_put_i32"
            | "bytes_put_i64"
            | "bytes_get_be"
            | "bytes_put_be"
            | "bytes_push_be"
            | "bytes_push_copy"
            | "bytes_copy"
            | "bytes_eq"
            | "bytes_eq_str"
            | "bytes_clear"
            | "bytes_truncate"
            | "bytes_from_str"
            | "bytes_put_text_int"
            | "bytes_parse_float"
            | "bytes_hash64"
            | "str_from_bytes"
            | "path_from_bytes"
            | "str_hash64"
            | "slice"
            | "crc32c"
            | "crc32c_update"
            | "len"
            | "str_len"
            | "int_str"
            | "parse_int"
            | "parse_float"
            | "float"
            | "to_int"
            | "floor"
            | "ceil"
            | "round"
            | "sqrt"
            | "abs"
            | "float_bits"
            | "float_from_bits"
            | "widen"
            | "wrapping_add"
            | "wrapping_sub"
            | "wrapping_mul"
            | "Ok"
            | "Err"
            | "Some"
            | "None"
            | "is_some"
            | "is_none"
            | "is_ok"
            | "is_err"
            | "own"
    )
}

/// Computes the set of non-`@export`, non-`@foreign`, effect-free user functions that transitively
/// call ONLY pure builtins and other pure user functions.
fn compute_pure_fns(prog: &Program, fn_map: &HashMap<&str, &FnDef>) -> HashSet<String> {
    fn block_pure_direct(b: &Block, fn_map: &HashMap<&str, &FnDef>, callees: &mut Vec<String>) -> bool {
        for st in &b.stmts {
            let ok = match st {
                Stmt::IndexAssign { index, value, .. } => {
                    expr_pure_direct(index, fn_map, callees) && expr_pure_direct(value, fn_map, callees)
                }
                Stmt::Let { value, .. }
                | Stmt::Var { value, .. }
                | Stmt::LetFields { value, .. }
                | Stmt::SetVar { value, .. }
                | Stmt::Assign { value, .. }
                | Stmt::Expr(value)
                | Stmt::Discard(value)
                | Stmt::Return(value, _) => expr_pure_direct(value, fn_map, callees),
                Stmt::LetPair { .. } => false,
                Stmt::While { cond, body, .. } => {
                    expr_pure_direct(cond, fn_map, callees) && block_pure_direct(body, fn_map, callees)
                }
                Stmt::Break(_) | Stmt::Continue(_) => true,
            };
            if !ok {
                return false;
            }
        }
        b.tail.as_ref().map_or(true, |t| expr_pure_direct(t, fn_map, callees))
    }

    fn expr_pure_direct(e: &Expr, fn_map: &HashMap<&str, &FnDef>, callees: &mut Vec<String>) -> bool {
        match &e.kind {
            ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) | ExprKind::Var(_) => true,
            ExprKind::Call { name, args, .. } => {
                let target_ok = if fn_map.contains_key(name.as_str()) {
                    callees.push(name.clone());
                    true
                } else {
                    is_pure_eval_builtin(name)
                };
                target_ok && args.iter().all(|a| expr_pure_direct(a, fn_map, callees))
            }
            ExprKind::Binary { lhs, rhs, .. } | ExprKind::Index { base: lhs, index: rhs } => {
                expr_pure_direct(lhs, fn_map, callees) && expr_pure_direct(rhs, fn_map, callees)
            }
            ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Field { base: x, .. } => {
                expr_pure_direct(x, fn_map, callees)
            }
            ExprKind::Try(x, conv) => {
                if let Some(c) = conv.borrow().as_deref() {
                    callees.push(c.to_string());
                }
                expr_pure_direct(x, fn_map, callees)
            }
            ExprKind::If { cond, then, els } => {
                expr_pure_direct(cond, fn_map, callees)
                    && block_pure_direct(then, fn_map, callees)
                    && els.as_ref().map_or(true, |b| block_pure_direct(b, fn_map, callees))
            }
            ExprKind::Block(b) | ExprKind::TryBlock(b) => block_pure_direct(b, fn_map, callees),
            ExprKind::StructLit { fields, .. } => fields.iter().all(|(_, v)| expr_pure_direct(v, fn_map, callees)),
            ExprKind::Variant { args, .. } | ExprKind::VecLit(args) => {
                args.iter().all(|a| expr_pure_direct(a, fn_map, callees))
            }
            ExprKind::Match { scrut, arms } => {
                expr_pure_direct(scrut, fn_map, callees)
                    && arms.iter().all(|a| expr_pure_direct(&a.body, fn_map, callees))
            }
            ExprKind::Is { scrut, .. } => expr_pure_direct(scrut, fn_map, callees),
            ExprKind::Spawn { .. }
            | ExprKind::With { .. }
            | ExprKind::Arena { .. }
            | ExprKind::NewIn { .. }
            | ExprKind::Decode { .. }
            | ExprKind::Method { .. }
            | ExprKind::StaticCall { .. }
            | ExprKind::Select { .. } => false,
        }
    }

    let mut direct_ok: HashMap<&str, bool> = HashMap::new();
    let mut deps: HashMap<&str, Vec<String>> = HashMap::new();
    for f in &prog.fns {
        let mut callees = Vec::new();
        let no_eff = f.effects.as_ref().map_or(true, |e| e.is_empty());
        let ok = f.foreign_attr().is_none()
            && !f.bodyless
            && no_eff
            && block_pure_direct(&f.body, fn_map, &mut callees);
        direct_ok.insert(f.name.as_str(), ok);
        deps.insert(f.name.as_str(), callees);
    }
    let mut pure: HashSet<String> = direct_ok
        .iter()
        .filter(|(_, &ok)| ok)
        .map(|(&n, _)| n.to_string())
        .collect();
    loop {
        let next: HashSet<String> = pure
            .iter()
            .filter(|n| {
                deps.get(n.as_str())
                    .map_or(false, |cs| cs.iter().all(|c| pure.contains(c)))
            })
            .cloned()
            .collect();
        if next.len() == pure.len() {
            break;
        }
        pure = next;
    }
    pure
}

fn checked_int_range(n: i128, ty: IntTy) -> Option<i128> {
    let (lo, hi) = ty.range();
    (n >= lo && n <= hi).then_some(n)
}

fn wrap_bits(v: u128, ty: IntTy) -> i128 {
    let bits = ty.bits();
    let mask = if bits == 128 { u128::MAX } else { (1u128 << bits) - 1 };
    let u = v & mask;
    if ty.signed() && (u >> (bits - 1)) & 1 == 1 {
        (u as i128) - (1i128 << bits)
    } else {
        u as i128
    }
}

fn eval_const_str(e: &Expr, ctx: &ConstCtx<'_>, shadowed: &HashSet<String>) -> Option<String> {
    match &e.kind {
        ExprKind::Str(s) => Some(s.clone()),
        ExprKind::Var(n) => {
            if shadowed.contains(n.as_str()) {
                None
            } else {
                ctx.static_strs.get(n.as_str()).cloned()
            }
        }
        ExprKind::Binary { op: BinOp::Add, lhs, rhs, .. } => {
            let mut a = eval_const_str(lhs, ctx, shadowed)?;
            let b = eval_const_str(rhs, ctx, shadowed)?;
            a.push_str(&b);
            Some(a)
        }
        ExprKind::Block(b) if b.stmts.is_empty() => eval_const_str(b.tail.as_deref()?, ctx, shadowed),
        _ => None,
    }
}

fn eval_const_scalar(e: &Expr, ctx: &ConstCtx<'_>, shadowed: &HashSet<String>) -> Option<ConstVal> {
    match &e.kind {
        ExprKind::Float(x) => Some(ConstVal::Float(canonical_f64_bits(*x))),
        ExprKind::Int(n, site) => {
            let ty = *site.borrow();
            if ty == IntTy::Float {
                return None;
            }
            Some(ConstVal::Int(*n as i128, ty))
        }
        ExprKind::Bool(b) => Some(ConstVal::Bool(*b)),
        ExprKind::Var(n) => {
            if shadowed.contains(n.as_str()) {
                None
            } else {
                ctx.statics.get(n.as_str()).copied()
            }
        }
        ExprKind::Neg(inner, site) => match eval_const_scalar(inner, ctx, shadowed)? {
            ConstVal::Float(bits) => {
                let x = f64::from_bits(bits);
                if x.is_nan() {
                    Some(ConstVal::Float(0x7ff8_0000_0000_0000))
                } else {
                    Some(ConstVal::Float(bits ^ 0x8000_0000_0000_0000))
                }
            }
            ConstVal::Int(v, inner_ty) => {
                let ty = *site.borrow();
                let ty = if ty == IntTy::Float { inner_ty } else { ty };
                if !ty.signed() {
                    return None;
                }
                checked_int_range(-v, ty).map(|r| ConstVal::Int(r, ty))
            }
            ConstVal::Bool(_) => None,
        },
        ExprKind::BitNot(inner, site) => match eval_const_scalar(inner, ctx, shadowed)? {
            ConstVal::Int(v, inner_ty) => {
                let ty = *site.borrow();
                let ty = if ty == IntTy::Float { inner_ty } else { ty };
                let r = if ty.signed() { !v } else { ty.range().1 - v };
                Some(ConstVal::Int(r, ty))
            }
            _ => None,
        },
        ExprKind::Not(inner) => match eval_const_scalar(inner, ctx, shadowed)? {
            ConstVal::Bool(b) => Some(ConstVal::Bool(!b)),
            _ => None,
        },
        ExprKind::Binary { op, lhs, rhs, ty } => {
            if *op == BinOp::And {
                return match eval_const_scalar(lhs, ctx, shadowed)? {
                    ConstVal::Bool(false) => Some(ConstVal::Bool(false)),
                    ConstVal::Bool(true) => match eval_const_scalar(rhs, ctx, shadowed)? {
                        ConstVal::Bool(b) => Some(ConstVal::Bool(b)),
                        _ => None,
                    },
                    _ => None,
                };
            }
            if *op == BinOp::Or {
                return match eval_const_scalar(lhs, ctx, shadowed)? {
                    ConstVal::Bool(true) => Some(ConstVal::Bool(true)),
                    ConstVal::Bool(false) => match eval_const_scalar(rhs, ctx, shadowed)? {
                        ConstVal::Bool(b) => Some(ConstVal::Bool(b)),
                        _ => None,
                    },
                    _ => None,
                };
            }
            let l = eval_const_scalar(lhs, ctx, shadowed)?;
            let r = eval_const_scalar(rhs, ctx, shadowed)?;
            let site_ty = *ty.borrow();
            match (op, l, r) {
                (BinOp::Add, ConstVal::Float(a), ConstVal::Float(b)) => {
                    Some(ConstVal::Float(canonical_f64_bits(f64::from_bits(a) + f64::from_bits(b))))
                }
                (BinOp::Sub, ConstVal::Float(a), ConstVal::Float(b)) => {
                    Some(ConstVal::Float(canonical_f64_bits(f64::from_bits(a) - f64::from_bits(b))))
                }
                (BinOp::Mul, ConstVal::Float(a), ConstVal::Float(b)) => {
                    Some(ConstVal::Float(canonical_f64_bits(f64::from_bits(a) * f64::from_bits(b))))
                }
                (BinOp::Div, ConstVal::Float(a), ConstVal::Float(b)) => {
                    Some(ConstVal::Float(canonical_f64_bits(f64::from_bits(a) / f64::from_bits(b))))
                }
                (BinOp::Lt, ConstVal::Float(a), ConstVal::Float(b)) => Some(ConstVal::Bool(f64::from_bits(a) < f64::from_bits(b))),
                (BinOp::Le, ConstVal::Float(a), ConstVal::Float(b)) => Some(ConstVal::Bool(f64::from_bits(a) <= f64::from_bits(b))),
                (BinOp::Gt, ConstVal::Float(a), ConstVal::Float(b)) => Some(ConstVal::Bool(f64::from_bits(a) > f64::from_bits(b))),
                (BinOp::Ge, ConstVal::Float(a), ConstVal::Float(b)) => Some(ConstVal::Bool(f64::from_bits(a) >= f64::from_bits(b))),
                (BinOp::Eq, ConstVal::Float(a), ConstVal::Float(b)) => Some(ConstVal::Bool(f64::from_bits(a) == f64::from_bits(b))),
                (BinOp::NotEq, ConstVal::Float(a), ConstVal::Float(b)) => Some(ConstVal::Bool(f64::from_bits(a) != f64::from_bits(b))),
                (op, ConstVal::Int(a, ta), ConstVal::Int(b, _)) => {
                    let ity = if site_ty == IntTy::Float { ta } else { site_ty };
                    match op {
                        BinOp::Add => checked_int_range(a.checked_add(b)?, ity).map(|v| ConstVal::Int(v, ity)),
                        BinOp::Sub => checked_int_range(a.checked_sub(b)?, ity).map(|v| ConstVal::Int(v, ity)),
                        BinOp::Mul => checked_int_range(a.checked_mul(b)?, ity).map(|v| ConstVal::Int(v, ity)),
                        BinOp::Div => {
                            if b == 0 {
                                return None;
                            }
                            checked_int_range(a.checked_div(b)?, ity).map(|v| ConstVal::Int(v, ity))
                        }
                        BinOp::Rem => {
                            if b == 0 {
                                return None;
                            }
                            checked_int_range(a.checked_div(b)?, ity)?;
                            Some(ConstVal::Int(a % b, ity))
                        }
                        BinOp::BitAnd => Some(ConstVal::Int(a & b, ity)),
                        BinOp::BitOr => Some(ConstVal::Int(a | b, ity)),
                        BinOp::BitXor => Some(ConstVal::Int(a ^ b, ity)),
                        BinOp::Shl => {
                            if b < 0 || b >= ity.bits() as i128 {
                                return None;
                            }
                            Some(ConstVal::Int(wrap_bits((a as u128) << (b as u32), ity), ity))
                        }
                        BinOp::Shr => {
                            if b < 0 || b >= ity.bits() as i128 {
                                return None;
                            }
                            Some(ConstVal::Int(a >> (b as u32), ity))
                        }
                        BinOp::Eq => Some(ConstVal::Bool(a == b)),
                        BinOp::NotEq => Some(ConstVal::Bool(a != b)),
                        BinOp::Lt => Some(ConstVal::Bool(a < b)),
                        BinOp::Le => Some(ConstVal::Bool(a <= b)),
                        BinOp::Gt => Some(ConstVal::Bool(a > b)),
                        BinOp::Ge => Some(ConstVal::Bool(a >= b)),
                        BinOp::And | BinOp::Or => None,
                    }
                }
                (BinOp::Eq, ConstVal::Bool(a), ConstVal::Bool(b)) => Some(ConstVal::Bool(a == b)),
                (BinOp::NotEq, ConstVal::Bool(a), ConstVal::Bool(b)) => Some(ConstVal::Bool(a != b)),
                _ => None,
            }
        }
        ExprKind::Call { name, args, .. } if !ctx.is_user_fn(name) => match (name.as_str(), args.as_slice()) {
            ("float_from_bits", [a]) => match eval_const_scalar(a, ctx, shadowed)? {
                ConstVal::Int(b, _) => {
                    let u = (b as i64) as u64;
                    Some(ConstVal::Float(canonical_f64_bits(f64::from_bits(u))))
                }
                _ => None,
            },
            ("float_bits", [a]) => match eval_const_scalar(a, ctx, shadowed)? {
                ConstVal::Float(bits) => {
                    let x = f64::from_bits(bits);
                    let u = canonical_f64_bits(x);
                    Some(ConstVal::Int((u as i64) as i128, IntTy::Int))
                }
                _ => None,
            },
            ("float", [a]) => match eval_const_scalar(a, ctx, shadowed)? {
                ConstVal::Int(v, _) => Some(ConstVal::Float(canonical_f64_bits((v as i64) as f64))),
                _ => None,
            },
            ("widen", [a]) => match eval_const_scalar(a, ctx, shadowed)? {
                ConstVal::Int(v, _) if v <= i64::MAX as i128 => Some(ConstVal::Int(v, IntTy::Int)),
                _ => None,
            },
            ("wrapping_add", [a, b]) => match (eval_const_scalar(a, ctx, shadowed)?, eval_const_scalar(b, ctx, shadowed)?) {
                (ConstVal::Int(x, _), ConstVal::Int(y, _)) => {
                    Some(ConstVal::Int((x as i64).wrapping_add(y as i64) as i128, IntTy::Int))
                }
                _ => None,
            },
            ("wrapping_sub", [a, b]) => match (eval_const_scalar(a, ctx, shadowed)?, eval_const_scalar(b, ctx, shadowed)?) {
                (ConstVal::Int(x, _), ConstVal::Int(y, _)) => {
                    Some(ConstVal::Int((x as i64).wrapping_sub(y as i64) as i128, IntTy::Int))
                }
                _ => None,
            },
            ("wrapping_mul", [a, b]) => match (eval_const_scalar(a, ctx, shadowed)?, eval_const_scalar(b, ctx, shadowed)?) {
                (ConstVal::Int(x, _), ConstVal::Int(y, _)) => {
                    Some(ConstVal::Int((x as i64).wrapping_mul(y as i64) as i128, IntTy::Int))
                }
                _ => None,
            },
            ("abs", [a]) => match eval_const_scalar(a, ctx, shadowed)? {
                ConstVal::Float(bits) => Some(ConstVal::Float(canonical_f64_bits(f64::from_bits(bits).abs()))),
                _ => None,
            },
            ("floor", [a]) => match eval_const_scalar(a, ctx, shadowed)? {
                ConstVal::Float(bits) => Some(ConstVal::Float(canonical_f64_bits(f64::from_bits(bits).floor()))),
                _ => None,
            },
            ("ceil", [a]) => match eval_const_scalar(a, ctx, shadowed)? {
                ConstVal::Float(bits) => Some(ConstVal::Float(canonical_f64_bits(f64::from_bits(bits).ceil()))),
                _ => None,
            },
            ("round", [a]) => match eval_const_scalar(a, ctx, shadowed)? {
                ConstVal::Float(bits) => Some(ConstVal::Float(canonical_f64_bits(f64::from_bits(bits).round()))),
                _ => None,
            },
            _ => None,
        },
        ExprKind::If { cond, then, els } => match eval_const_scalar(cond, ctx, shadowed)? {
            ConstVal::Bool(true) if then.stmts.is_empty() => eval_const_scalar(then.tail.as_deref()?, ctx, shadowed),
            ConstVal::Bool(false) => {
                let eb = els.as_ref()?;
                if eb.stmts.is_empty() {
                    eval_const_scalar(eb.tail.as_deref()?, ctx, shadowed)
                } else {
                    None
                }
            }
            _ => None,
        },
        ExprKind::Block(b) if b.stmts.is_empty() => eval_const_scalar(b.tail.as_deref()?, ctx, shadowed),
        _ => None,
    }
}

fn push_const_to_vec_data(data: &mut TableData, elem: TableElem, v: ConstVal) -> bool {
    match (data, elem, v) {
        (TableData::F64(buf), TableElem::Float, ConstVal::Float(bits)) => {
            buf.push(bits);
            true
        }
        (TableData::I64(buf), TableElem::Int(ity @ (IntTy::Int | IntTy::Int64)), ConstVal::Int(n, _)) => {
            if checked_int_range(n, ity).is_none() {
                return false;
            }
            buf.push(n as i64);
            true
        }
        (TableData::I32(buf), TableElem::Int(IntTy::Int32), ConstVal::Int(n, _)) => {
            if checked_int_range(n, IntTy::Int32).is_none() {
                return false;
            }
            buf.push(n as i32);
            true
        }
        (TableData::I16(buf), TableElem::Int(IntTy::Int16), ConstVal::Int(n, _)) => {
            if checked_int_range(n, IntTy::Int16).is_none() {
                return false;
            }
            buf.push(n as i16);
            true
        }
        (TableData::I8(buf), TableElem::Int(IntTy::Int8), ConstVal::Int(n, _)) => {
            if checked_int_range(n, IntTy::Int8).is_none() {
                return false;
            }
            buf.push(n as i8);
            true
        }
        (TableData::U64(buf), TableElem::Int(IntTy::UInt64), ConstVal::Int(n, _)) => {
            if checked_int_range(n, IntTy::UInt64).is_none() {
                return false;
            }
            buf.push(n as u64);
            true
        }
        (TableData::U32(buf), TableElem::Int(IntTy::UInt32), ConstVal::Int(n, _)) => {
            if checked_int_range(n, IntTy::UInt32).is_none() {
                return false;
            }
            buf.push(n as u32);
            true
        }
        (TableData::U16(buf), TableElem::Int(IntTy::UInt16), ConstVal::Int(n, _)) => {
            if checked_int_range(n, IntTy::UInt16).is_none() {
                return false;
            }
            buf.push(n as u16);
            true
        }
        (TableData::U8(buf), TableElem::Int(IntTy::UInt8), ConstVal::Int(n, _)) => {
            if checked_int_range(n, IntTy::UInt8).is_none() {
                return false;
            }
            buf.push(n as u8);
            true
        }
        _ => false,
    }
}

fn set_const_in_vec_data(data: &mut TableData, elem: TableElem, idx: usize, v: ConstVal) -> bool {
    match (data, elem, v) {
        (TableData::F64(buf), TableElem::Float, ConstVal::Float(bits)) if idx < buf.len() => {
            buf[idx] = bits;
            true
        }
        (TableData::I64(buf), TableElem::Int(ity @ (IntTy::Int | IntTy::Int64)), ConstVal::Int(n, _)) if idx < buf.len() => {
            if checked_int_range(n, ity).is_none() {
                return false;
            }
            buf[idx] = n as i64;
            true
        }
        (TableData::I32(buf), TableElem::Int(IntTy::Int32), ConstVal::Int(n, _)) if idx < buf.len() => {
            if checked_int_range(n, IntTy::Int32).is_none() {
                return false;
            }
            buf[idx] = n as i32;
            true
        }
        (TableData::I16(buf), TableElem::Int(IntTy::Int16), ConstVal::Int(n, _)) if idx < buf.len() => {
            if checked_int_range(n, IntTy::Int16).is_none() {
                return false;
            }
            buf[idx] = n as i16;
            true
        }
        (TableData::I8(buf), TableElem::Int(IntTy::Int8), ConstVal::Int(n, _)) if idx < buf.len() => {
            if checked_int_range(n, IntTy::Int8).is_none() {
                return false;
            }
            buf[idx] = n as i8;
            true
        }
        (TableData::U64(buf), TableElem::Int(IntTy::UInt64), ConstVal::Int(n, _)) if idx < buf.len() => {
            if checked_int_range(n, IntTy::UInt64).is_none() {
                return false;
            }
            buf[idx] = n as u64;
            true
        }
        (TableData::U32(buf), TableElem::Int(IntTy::UInt32), ConstVal::Int(n, _)) if idx < buf.len() => {
            if checked_int_range(n, IntTy::UInt32).is_none() {
                return false;
            }
            buf[idx] = n as u32;
            true
        }
        (TableData::U16(buf), TableElem::Int(IntTy::UInt16), ConstVal::Int(n, _)) if idx < buf.len() => {
            if checked_int_range(n, IntTy::UInt16).is_none() {
                return false;
            }
            buf[idx] = n as u16;
            true
        }
        (TableData::U8(buf), TableElem::Int(IntTy::UInt8), ConstVal::Int(n, _)) if idx < buf.len() => {
            if checked_int_range(n, IntTy::UInt8).is_none() {
                return false;
            }
            buf[idx] = n as u8;
            true
        }
        _ => false,
    }
}

fn empty_vec_data(elem: TableElem, cap: usize) -> Option<TableData> {
    Some(match elem {
        TableElem::Float => TableData::F64(Vec::with_capacity(cap)),
        TableElem::Int(IntTy::Int | IntTy::Int64) => TableData::I64(Vec::with_capacity(cap)),
        TableElem::Int(IntTy::Int32) => TableData::I32(Vec::with_capacity(cap)),
        TableElem::Int(IntTy::Int16) => TableData::I16(Vec::with_capacity(cap)),
        TableElem::Int(IntTy::Int8) => TableData::I8(Vec::with_capacity(cap)),
        TableElem::Int(IntTy::UInt64) => TableData::U64(Vec::with_capacity(cap)),
        TableElem::Int(IntTy::UInt32) => TableData::U32(Vec::with_capacity(cap)),
        TableElem::Int(IntTy::UInt16) => TableData::U16(Vec::with_capacity(cap)),
        TableElem::Int(IntTy::UInt8) => TableData::U8(Vec::with_capacity(cap)),
        TableElem::Int(IntTy::Float) | TableElem::Bytes => return None,
    })
}

fn elem_of_const_val(v: ConstVal) -> Option<TableElem> {
    match v {
        ConstVal::Float(_) => Some(TableElem::Float),
        ConstVal::Int(_, ity) if ity != IntTy::Float => Some(TableElem::Int(ity)),
        _ => None,
    }
}

/// Evaluates `[c_0, c_1, ...]` with `1 <= len <= MAX_RO_LEN`.
fn try_eval_vec_lit(
    elems: &[Expr],
    expected: Option<TableElem>,
    ctx: &ConstCtx<'_>,
    shadowed: &HashSet<String>,
) -> Option<(TableElem, TableData, usize)> {
    if elems.is_empty() || elems.len() > MAX_RO_LEN {
        return None;
    }
    let first = eval_const_scalar(&elems[0], ctx, shadowed)?;
    let elem_ty = match expected {
        Some(te) if te != TableElem::Bytes => te,
        _ => elem_of_const_val(first)?,
    };
    let mut data = empty_vec_data(elem_ty, elems.len())?;
    if !push_const_to_vec_data(&mut data, elem_ty, first) {
        return None;
    }
    for e in &elems[1..] {
        let v = eval_const_scalar(e, ctx, shadowed)?;
        if expected.is_none() && elem_of_const_val(v) != Some(elem_ty) {
            return None;
        }
        if !push_const_to_vec_data(&mut data, elem_ty, v) {
            return None;
        }
    }
    Some((elem_ty, data, 0))
}

/// Evaluates `vec_fill(N_const, c_const)` with `1 <= N <= MAX_RO_LEN`.
fn try_eval_vec_fill(
    args: &[Expr],
    expected: Option<TableElem>,
    ctx: &ConstCtx<'_>,
    shadowed: &HashSet<String>,
) -> Option<(TableElem, TableData, usize)> {
    let [n_expr, val_expr] = args else { return None };
    let ConstVal::Int(n, _) = eval_const_scalar(n_expr, ctx, shadowed)? else { return None };
    if n < 1 || n > MAX_RO_LEN as i128 {
        return None;
    }
    let n = n as usize;
    let val = eval_const_scalar(val_expr, ctx, shadowed)?;
    let elem_ty = match expected {
        Some(te) if te != TableElem::Bytes => te,
        _ => elem_of_const_val(val)?,
    };
    let mut data = empty_vec_data(elem_ty, n)?;
    for _ in 0..n {
        if !push_const_to_vec_data(&mut data, elem_ty, val) {
            return None;
        }
    }
    Some((elem_ty, data, 0))
}

/// Evaluates `bytes_from_str(const_nonempty_str)`.
fn try_eval_bytes_from_str(
    args: &[Expr],
    ctx: &ConstCtx<'_>,
    shadowed: &HashSet<String>,
) -> Option<(TableElem, TableData, usize)> {
    let [s_expr] = args else { return None };
    let s = eval_const_str(s_expr, ctx, shadowed)?;
    if s.is_empty() || s.len() > MAX_RO_LEN {
        return None;
    }
    let b = s.into_bytes();
    let cap = b.len();
    Some((TableElem::Bytes, TableData::Bytes(b), cap))
}

/// State of an in-progress constant builder (`Vec` or `Bytes`).
enum BuilderState {
    Vec { elem: Option<TableElem>, data: Option<TableData> },
    Bytes { buf: Vec<u8>, cap: usize },
}

fn start_builder(
    init: &Expr,
    ty_ann: Option<TableElem>,
    ctx: &ConstCtx<'_>,
    shadowed: &HashSet<String>,
) -> Option<BuilderState> {
    match &init.kind {
        ExprKind::VecLit(elems) => {
            if elems.is_empty() {
                if ty_ann == Some(TableElem::Bytes) {
                    return None;
                }
                let data = ty_ann.and_then(|e| empty_vec_data(e, 0));
                Some(BuilderState::Vec { elem: ty_ann, data })
            } else {
                let (e, d, _) = try_eval_vec_lit(elems, ty_ann, ctx, shadowed)?;
                Some(BuilderState::Vec { elem: Some(e), data: Some(d) })
            }
        }
        ExprKind::Call { name, args, .. } if !ctx.is_user_fn(name) => match (name.as_str(), args.as_slice()) {
            ("vec_new", []) => {
                if ty_ann == Some(TableElem::Bytes) {
                    return None;
                }
                let data = ty_ann.and_then(|e| empty_vec_data(e, 0));
                Some(BuilderState::Vec { elem: ty_ann, data })
            }
            ("vec_with_cap", [cap_e]) => {
                if ty_ann == Some(TableElem::Bytes) {
                    return None;
                }
                let ConstVal::Int(c, _) = eval_const_scalar(cap_e, ctx, shadowed)? else { return None };
                if c < 0 || c > MAX_RO_LEN as i128 {
                    return None;
                }
                let data = ty_ann.and_then(|e| empty_vec_data(e, c as usize));
                Some(BuilderState::Vec { elem: ty_ann, data })
            }
            ("vec_fill", _) => {
                let [n_e, val_e] = args.as_slice() else { return None };
                let ConstVal::Int(n, _) = eval_const_scalar(n_e, ctx, shadowed)? else { return None };
                if n == 0 {
                    let val = eval_const_scalar(val_e, ctx, shadowed)?;
                    let e = ty_ann.or_else(|| elem_of_const_val(val))?;
                    return Some(BuilderState::Vec { elem: Some(e), data: empty_vec_data(e, 0) });
                }
                let (e, d, _) = try_eval_vec_fill(args, ty_ann, ctx, shadowed)?;
                Some(BuilderState::Vec { elem: Some(e), data: Some(d) })
            }
            ("bytes_new", [n_e]) => {
                let ConstVal::Int(n, _) = eval_const_scalar(n_e, ctx, shadowed)? else { return None };
                if n < 0 || n > MAX_RO_LEN as i128 {
                    return None;
                }
                let n = n as usize;
                Some(BuilderState::Bytes { buf: vec![0u8; n], cap: n })
            }
            ("bytes_with_cap", [c_e]) => {
                let ConstVal::Int(c, _) = eval_const_scalar(c_e, ctx, shadowed)? else { return None };
                if c < 0 || c > MAX_RO_LEN as i128 {
                    return None;
                }
                let c = c as usize;
                Some(BuilderState::Bytes { buf: Vec::with_capacity(c), cap: c })
            }
            ("bytes_from_str", _) => {
                let [s_e] = args.as_slice() else { return None };
                let s = eval_const_str(s_e, ctx, shadowed)?;
                if s.len() > MAX_RO_LEN {
                    return None;
                }
                let b = s.into_bytes();
                let cap = b.len();
                Some(BuilderState::Bytes { buf: b, cap })
            }
            _ => None,
        },
        _ => None,
    }
}

fn step_builder(
    state: &mut BuilderState,
    var_name: &str,
    stmt: &Stmt,
    ctx: &ConstCtx<'_>,
    shadowed: &HashSet<String>,
) -> bool {
    match state {
        BuilderState::Vec { elem, data } => match stmt {
            Stmt::Expr(Expr { kind: ExprKind::Call { name, args, .. }, .. })
            | Stmt::Discard(Expr { kind: ExprKind::Call { name, args, .. }, .. })
                if !ctx.is_user_fn(name) =>
            {
                match (name.as_str(), args.as_slice()) {
                    ("vec_push", [Expr { kind: ExprKind::Var(v), .. }, val_e]) if v == var_name => {
                        let Some(val) = eval_const_scalar(val_e, ctx, shadowed) else { return false };
                        let e = match *elem {
                            Some(e) => e,
                            None => {
                                let Some(inferred) = elem_of_const_val(val) else { return false };
                                *elem = Some(inferred);
                                inferred
                            }
                        };
                        if data.is_none() {
                            *data = empty_vec_data(e, 8);
                        }
                        let Some(d) = data.as_mut() else { return false };
                        if d.len() >= MAX_RO_LEN {
                            return false;
                        }
                        push_const_to_vec_data(d, e, val)
                    }
                    ("vec_set", [Expr { kind: ExprKind::Var(v), .. }, idx_e, val_e]) if v == var_name => {
                        let Some(ConstVal::Int(idx, _)) = eval_const_scalar(idx_e, ctx, shadowed) else { return false };
                        if idx < 0 {
                            return false;
                        }
                        let Some(val) = eval_const_scalar(val_e, ctx, shadowed) else { return false };
                        let (Some(e), Some(d)) = (*elem, data.as_mut()) else { return false };
                        set_const_in_vec_data(d, e, idx as usize, val)
                    }
                    _ => false,
                }
            }
            Stmt::IndexAssign { base, vec_path, index, path, value, .. }
                if base == var_name && vec_path.is_empty() && path.is_empty() =>
            {
                let Some(ConstVal::Int(idx, _)) = eval_const_scalar(index, ctx, shadowed) else { return false };
                if idx < 0 {
                    return false;
                }
                let Some(val) = eval_const_scalar(value, ctx, shadowed) else { return false };
                let (Some(e), Some(d)) = (*elem, data.as_mut()) else { return false };
                set_const_in_vec_data(d, e, idx as usize, val)
            }
            _ => false,
        },
        BuilderState::Bytes { buf, cap } => {
            let call = match stmt {
                Stmt::Expr(e) | Stmt::Discard(e) => e,
                _ => return false,
            };
            let ExprKind::Call { name, args, .. } = &call.kind else { return false };
            if ctx.is_user_fn(name) {
                return false;
            }
            match (name.as_str(), args.as_slice()) {
                ("bytes_push_be", [Expr { kind: ExprKind::Var(v), .. }, w_e, val_e]) if v == var_name => {
                    let Some(ConstVal::Int(w, _)) = eval_const_scalar(w_e, ctx, shadowed) else { return false };
                    let Some(ConstVal::Int(val, _)) = eval_const_scalar(val_e, ctx, shadowed) else { return false };
                    if !(1..=8).contains(&w) {
                        return false;
                    }
                    let w = w as usize;
                    if buf.len() + w > MAX_RO_LEN {
                        return false;
                    }
                    let u = val as u64;
                    for k in 0..w {
                        buf.push((u >> (8 * (w - 1 - k))) as u8);
                    }
                    if buf.len() > *cap {
                        *cap = (*cap * 2).max(buf.len()).min(268_435_456);
                    }
                    true
                }
                ("bytes_put_be", [Expr { kind: ExprKind::Var(v), .. }, off_e, w_e, val_e]) if v == var_name => {
                    let Some(ConstVal::Int(off, _)) = eval_const_scalar(off_e, ctx, shadowed) else { return false };
                    let Some(ConstVal::Int(w, _)) = eval_const_scalar(w_e, ctx, shadowed) else { return false };
                    let Some(ConstVal::Int(val, _)) = eval_const_scalar(val_e, ctx, shadowed) else { return false };
                    if !(1..=8).contains(&w) || off < 0 {
                        return false;
                    }
                    let (off, w) = (off as usize, w as usize);
                    if off > buf.len() || off + w > *cap {
                        return false;
                    }
                    if off + w > buf.len() {
                        buf.resize(off + w, 0);
                    }
                    let u = val as u64;
                    for k in 0..w {
                        buf[off + k] = (u >> (8 * (w - 1 - k))) as u8;
                    }
                    true
                }
                ("bytes_put_i16" | "bytes_put_i32" | "bytes_put_i64", [Expr { kind: ExprKind::Var(v), .. }, off_e, val_e])
                    if v == var_name =>
                {
                    let w = match name.as_str() {
                        "bytes_put_i16" => 2usize,
                        "bytes_put_i32" => 4usize,
                        _ => 8usize,
                    };
                    let Some(ConstVal::Int(off, _)) = eval_const_scalar(off_e, ctx, shadowed) else { return false };
                    let Some(ConstVal::Int(val, _)) = eval_const_scalar(val_e, ctx, shadowed) else { return false };
                    if off < 0 {
                        return false;
                    }
                    let off = off as usize;
                    if off > buf.len() || off + w > *cap {
                        return false;
                    }
                    if off + w > buf.len() {
                        buf.resize(off + w, 0);
                    }
                    let u = val as u64;
                    for k in 0..w {
                        buf[off + k] = (u >> (8 * (w - 1 - k))) as u8;
                    }
                    true
                }
                ("bytes_set", [Expr { kind: ExprKind::Var(v), .. }, off_e, val_e]) if v == var_name => {
                    let Some(ConstVal::Int(off, _)) = eval_const_scalar(off_e, ctx, shadowed) else { return false };
                    let Some(ConstVal::Int(val, _)) = eval_const_scalar(val_e, ctx, shadowed) else { return false };
                    if off < 0 || !(0..=255).contains(&val) {
                        return false;
                    }
                    let off = off as usize;
                    if off > buf.len() || off + 1 > *cap {
                        return false;
                    }
                    if off + 1 > buf.len() {
                        buf.resize(off + 1, 0);
                    }
                    buf[off] = val as u8;
                    true
                }
                ("bytes_push_copy", [Expr { kind: ExprKind::Var(v), .. }, src_e, soff_e, n_e]) if v == var_name => {
                    let Some((_, TableData::Bytes(src), _)) = try_eval_const_bytes_expr(src_e, ctx, shadowed) else { return false };
                    let Some(ConstVal::Int(soff, _)) = eval_const_scalar(soff_e, ctx, shadowed) else { return false };
                    let Some(ConstVal::Int(n, _)) = eval_const_scalar(n_e, ctx, shadowed) else { return false };
                    if soff < 0 || n < 0 {
                        return false;
                    }
                    let (soff, n) = (soff as usize, n as usize);
                    if soff > src.len() || n > src.len() - soff || buf.len() + n > MAX_RO_LEN {
                        return false;
                    }
                    buf.extend_from_slice(&src[soff..soff + n]);
                    if buf.len() > *cap {
                        *cap = (*cap * 2).max(buf.len()).min(268_435_456);
                    }
                    true
                }
                ("bytes_copy", [Expr { kind: ExprKind::Var(v), .. }, doff_e, src_e, soff_e, n_e]) if v == var_name => {
                    let Some((_, TableData::Bytes(src), _)) = try_eval_const_bytes_expr(src_e, ctx, shadowed) else { return false };
                    let Some(ConstVal::Int(doff, _)) = eval_const_scalar(doff_e, ctx, shadowed) else { return false };
                    let Some(ConstVal::Int(soff, _)) = eval_const_scalar(soff_e, ctx, shadowed) else { return false };
                    let Some(ConstVal::Int(n, _)) = eval_const_scalar(n_e, ctx, shadowed) else { return false };
                    if doff < 0 || soff < 0 || n < 0 {
                        return false;
                    }
                    let (doff, soff, n) = (doff as usize, soff as usize, n as usize);
                    if soff > src.len() || n > src.len() - soff || doff > buf.len() || doff + n > *cap {
                        return false;
                    }
                    if doff + n > buf.len() {
                        buf.resize(doff + n, 0);
                    }
                    buf[doff..doff + n].copy_from_slice(&src[soff..soff + n]);
                    true
                }
                ("bytes_clear", [Expr { kind: ExprKind::Var(v), .. }]) if v == var_name => {
                    buf.clear();
                    true
                }
                ("bytes_truncate", [Expr { kind: ExprKind::Var(v), .. }, n_e]) if v == var_name => {
                    let Some(ConstVal::Int(n, _)) = eval_const_scalar(n_e, ctx, shadowed) else { return false };
                    if n < 0 || (n as usize) > buf.len() {
                        return false;
                    }
                    buf.truncate(n as usize);
                    true
                }
                _ => false,
            }
        }
    }
}

fn finish_builder(state: BuilderState) -> Option<(TableElem, TableData, usize)> {
    match state {
        BuilderState::Vec { elem: Some(e), data: Some(d) } if d.len() >= 1 && d.len() <= MAX_RO_LEN => Some((e, d, 0)),
        BuilderState::Bytes { buf, cap } if !buf.is_empty() && buf.len() <= MAX_RO_LEN && cap <= 268_435_456 => {
            let eff_cap = cap.max(buf.len());
            Some((TableElem::Bytes, TableData::Bytes(buf), eff_cap))
        }
        _ => None,
    }
}

fn try_eval_const_bytes_expr(
    e: &Expr,
    ctx: &ConstCtx<'_>,
    shadowed: &HashSet<String>,
) -> Option<(TableElem, TableData, usize)> {
    match &e.kind {
        ExprKind::Call { name, args, .. } if name == "bytes_from_str" && !ctx.is_user_fn(name) => {
            try_eval_bytes_from_str(args, ctx, shadowed)
        }
        ExprKind::Block(b) => try_eval_builder_block(b, Some(TableElem::Bytes), ctx, shadowed),
        _ => None,
    }
}

/// Evaluates a whole block `{ (let|var) v = init; ops...; v }` (or ending with `return v;`),
/// or a single-expression block `{ <const_table_expr> }`.
fn try_eval_builder_block(
    b: &Block,
    expected: Option<TableElem>,
    ctx: &ConstCtx<'_>,
    shadowed: &HashSet<String>,
) -> Option<(TableElem, TableData, usize)> {
    if b.stmts.is_empty() {
        let tail = b.tail.as_deref()?;
        return try_eval_direct_table_expr(tail, expected, ctx, shadowed);
    }
    if b.stmts.len() == 1 && b.tail.is_none() {
        if let Stmt::Return(e, _) = &b.stmts[0] {
            return try_eval_direct_table_expr(e, expected, ctx, shadowed);
        }
    }
    let (var_name, ty_ann, init_expr) = match &b.stmts[0] {
        Stmt::Let { name, ty, value, .. } | Stmt::Var { name, ty, value, .. } => {
            (name.as_str(), ty.as_ref().and_then(table_elem_of_type).or(expected), value)
        }
        _ => return None,
    };
    let mut ops_end = b.stmts.len();
    let returned_var = if let Some(tail) = &b.tail {
        match &tail.kind {
            ExprKind::Var(v) => v.as_str(),
            _ => return None,
        }
    } else {
        ops_end -= 1;
        match b.stmts.last()? {
            Stmt::Return(Expr { kind: ExprKind::Var(v), .. }, _) => v.as_str(),
            _ => return None,
        }
    };
    if returned_var != var_name {
        return None;
    }
    let mut state = start_builder(init_expr, ty_ann, ctx, shadowed)?;
    let mut step_sh = shadowed.clone();
    step_sh.insert(var_name.to_string());
    for st in &b.stmts[1..ops_end] {
        if !step_builder(&mut state, var_name, st, ctx, &step_sh) {
            return None;
        }
    }
    finish_builder(state)
}

/// Direct AST recognition (without interpreter) for a single table expression.
fn try_eval_direct_table_expr(
    e: &Expr,
    expected: Option<TableElem>,
    ctx: &ConstCtx<'_>,
    shadowed: &HashSet<String>,
) -> Option<(TableElem, TableData, usize)> {
    match &e.kind {
        ExprKind::VecLit(elems) => try_eval_vec_lit(elems, expected, ctx, shadowed),
        ExprKind::Call { name, args, .. } if !ctx.is_user_fn(name) => match name.as_str() {
            "vec_fill" => try_eval_vec_fill(args, expected, ctx, shadowed),
            "bytes_from_str" => try_eval_bytes_from_str(args, ctx, shadowed),
            _ => None,
        },
        ExprKind::Block(b) => try_eval_builder_block(b, expected, ctx, shadowed),
        _ => None,
    }
}

/// Materializes a compile-time constant call argument into a closed AST literal expression
/// (free of any caller variable names) for bounded pure-call evaluation.
fn const_arg_to_lit_expr(e: &Expr, ctx: &ConstCtx<'_>, shadowed: &HashSet<String>) -> Option<(Expr, String)> {
    if let Some(v) = eval_const_scalar(e, ctx, shadowed) {
        return match v {
            ConstVal::Float(bits) => {
                let b_i64 = bits as i64;
                let i_expr = if b_i64 == i64::MIN {
                    Expr {
                        line: 0,
                        kind: ExprKind::Binary {
                            op: BinOp::Sub,
                            lhs: Box::new(Expr {
                                line: 0,
                                kind: ExprKind::Neg(
                                    Box::new(Expr { line: 0, kind: ExprKind::Int(i64::MAX, int_site()) }),
                                    int_site(),
                                ),
                            }),
                            rhs: Box::new(Expr { line: 0, kind: ExprKind::Int(1, int_site()) }),
                            ty: int_site(),
                        },
                    }
                } else if b_i64 < 0 {
                    Expr {
                        line: 0,
                        kind: ExprKind::Neg(
                            Box::new(Expr { line: 0, kind: ExprKind::Int(-b_i64, int_site()) }),
                            int_site(),
                        ),
                    }
                } else {
                    Expr { line: 0, kind: ExprKind::Int(b_i64, int_site()) }
                };
                let expr = Expr {
                    line: 0,
                    kind: ExprKind::Call {
                        name: "float_from_bits".to_string(),
                        args: vec![i_expr],
                        inst: inst_site(),
                    },
                };
                Some((expr, format!("f:{:016x}", bits)))
            }
            ConstVal::Int(n, ty) => {
                let site = int_site();
                *site.borrow_mut() = ty;
                if n == i64::MIN as i128 {
                    let s1 = int_site();
                    *s1.borrow_mut() = ty;
                    let s2 = int_site();
                    *s2.borrow_mut() = ty;
                    let s3 = int_site();
                    *s3.borrow_mut() = ty;
                    let expr = Expr {
                        line: 0,
                        kind: ExprKind::Binary {
                            op: BinOp::Sub,
                            lhs: Box::new(Expr {
                                line: 0,
                                kind: ExprKind::Neg(
                                    Box::new(Expr { line: 0, kind: ExprKind::Int(i64::MAX, s1) }),
                                    s2,
                                ),
                            }),
                            rhs: Box::new(Expr { line: 0, kind: ExprKind::Int(1, s3) }),
                            ty: site,
                        },
                    };
                    Some((expr, format!("i:{:?}:{}", ty, n)))
                } else if n < 0 {
                    let s1 = int_site();
                    *s1.borrow_mut() = ty;
                    let expr = Expr {
                        line: 0,
                        kind: ExprKind::Neg(
                            Box::new(Expr { line: 0, kind: ExprKind::Int((-n) as i64, s1) }),
                            site,
                        ),
                    };
                    Some((expr, format!("i:{:?}:{}", ty, n)))
                } else if n <= i64::MAX as i128 {
                    let expr = Expr { line: 0, kind: ExprKind::Int(n as i64, site) };
                    Some((expr, format!("i:{:?}:{}", ty, n)))
                } else {
                    None
                }
            }
            ConstVal::Bool(b) => Some((
                Expr { line: 0, kind: ExprKind::Bool(b) },
                if b { "b:1".to_string() } else { "b:0".to_string() },
            )),
        };
    }
    if let Some(s) = eval_const_str(e, ctx, shadowed) {
        let key = format!("s:{}:{}", s.len(), s);
        return Some((Expr { line: 0, kind: ExprKind::Str(s) }, key));
    }
    if let ExprKind::Call { name, args: sub, .. } = &e.kind {
        if name == "bytes_from_str" && !ctx.is_user_fn(name) && sub.len() == 1 {
            let s = eval_const_str(&sub[0], ctx, shadowed)?;
            let key = format!("B:{}:{}", s.len(), s);
            let expr = Expr {
                line: 0,
                kind: ExprKind::Call {
                    name: "bytes_from_str".to_string(),
                    args: vec![Expr { line: 0, kind: ExprKind::Str(s) }],
                    inst: inst_site(),
                },
            };
            return Some((expr, key));
        }
    }
    None
}

/// Evaluates a pure user function call `callee(const_args...)` returning `Vec[num]` or `Bytes`
/// using the Caiman interpreter with a strict cooperative deadline.
fn try_eval_pure_call_via_interp(
    callee: &str,
    args: &[Expr],
    ret_elem: TableElem,
    ctx: &ConstCtx<'_>,
    shadowed: &HashSet<String>,
) -> Option<(TableData, usize)> {
    if !ctx.pure_fns.contains(callee) {
        return None;
    }
    let mut lit_args = Vec::with_capacity(args.len());
    let mut cache_key = String::from(callee);
    cache_key.push('(');
    for (i, a) in args.iter().enumerate() {
        let (lit_e, key_part) = const_arg_to_lit_expr(a, ctx, shadowed)?;
        if i > 0 {
            cache_key.push(',');
        }
        cache_key.push_str(&key_part);
        lit_args.push(lit_e);
    }
    cache_key.push(')');
    if let Some(cached) = ctx.interp_cache.borrow().get(&cache_key) {
        return cached.clone();
    }
    let res = run_pure_call_interp(callee, &lit_args, ret_elem, ctx);
    ctx.interp_cache.borrow_mut().insert(cache_key, res.clone());
    res
}

fn run_pure_call_interp(
    callee: &str,
    args: &[Expr],
    ret_elem: TableElem,
    ctx: &ConstCtx<'_>,
) -> Option<(TableData, usize)> {
    // Build a minimal Program containing only the transitive callees of `callee` plus a wrapper `main()`.
    let mut keep_fns: HashSet<String> = HashSet::new();
    let mut work: Vec<String> = vec![callee.to_string()];
    while let Some(n) = work.pop() {
        if !keep_fns.insert(n.clone()) {
            continue;
        }
        if let Some(f) = ctx.fn_map.get(n.as_str()) {
            collect_direct_callees_block(&f.body, &mut work);
        }
    }

    let mut eval_prog = Program {
        fns: ctx
            .prog
            .fns
            .iter()
            .filter(|f| f.name != "main" && keep_fns.contains(&f.name))
            .cloned()
            .collect(),
        impls: ctx.prog.impls.clone(),
        converts: ctx.prog.converts.clone(),
        traits: Vec::new(),
        trait_impls: Vec::new(),
        structs: ctx.prog.structs.clone(),
        enums: ctx.prog.enums.clone(),
        statics: ctx.prog.statics.clone(),
        tests: Vec::new(),
        examples: Vec::new(),
        benches: Vec::new(),
        registries: Vec::new(),
        imported_from: 0,
    };

    let call_expr = Expr {
        line: 0,
        kind: ExprKind::Call {
            name: callee.to_string(),
            args: args.to_vec(),
            inst: inst_site(),
        },
    };
    eval_prog.fns.push(build_eval_main(call_expr, ret_elem));

    let deadline = Some(Instant::now() + Duration::from_millis(CONST_EVAL_TIMEOUT_MS));
    let out = crate::interp::run_unit_until(&eval_prog, None, Vec::new(), deadline);
    if out.timed_out || out.error.is_some() || !out.failures.is_empty() {
        return None;
    }
    if let Some(code) = out.exit_status {
        if code != 0 {
            return None;
        }
    }

    let mut lines = out
        .trace
        .iter()
        .filter_map(|l| l.split_once("riverflow 0 prints: ").map(|(_, v)| v.trim()));
    let n: usize = lines.next()?.parse::<i64>().ok().and_then(|v| usize::try_from(v).ok())?;
    if n == 0 || n > MAX_RO_LEN {
        return None;
    }

    match ret_elem {
        TableElem::Bytes => {
            let bcap: usize = lines.next()?.parse::<i64>().ok().and_then(|v| usize::try_from(v).ok())?;
            if bcap < n || bcap > 268_435_456 {
                return None;
            }
            let mut buf = Vec::with_capacity(n);
            let chunks = n / 8;
            for _ in 0..chunks {
                let w: i64 = lines.next()?.parse().ok()?;
                buf.extend_from_slice(&(w as u64).to_be_bytes());
            }
            for _ in 0..(n % 8) {
                let b: i64 = lines.next()?.parse().ok()?;
                if !(0..=255).contains(&b) {
                    return None;
                }
                buf.push(b as u8);
            }
            if lines.next().is_some() || buf.len() != n {
                return None;
            }
            Some((TableData::Bytes(buf), bcap))
        }
        TableElem::Float | TableElem::Int(IntTy::Float) => {
            let mut buf = Vec::with_capacity(n);
            for _ in 0..n {
                let bits_i: i64 = lines.next()?.parse().ok()?;
                let u = bits_i as u64;
                buf.push(canonical_f64_bits(f64::from_bits(u)));
            }
            if lines.next().is_some() {
                return None;
            }
            Some((TableData::F64(buf), 0))
        }
        TableElem::Int(ity) => {
            let mut data = empty_vec_data(ret_elem, n)?;
            for _ in 0..n {
                let v: i128 = lines.next()?.parse().ok()?;
                if !push_const_to_vec_data(&mut data, ret_elem, ConstVal::Int(v, ity)) {
                    return None;
                }
            }
            if lines.next().is_some() || data.len() != n {
                return None;
            }
            Some((data, 0))
        }
    }
}

fn collect_direct_callees_block(b: &Block, out: &mut Vec<String>) {
    fn walk_e(e: &Expr, out: &mut Vec<String>) {
        match &e.kind {
            ExprKind::Call { name, args, .. } => {
                out.push(name.clone());
                for a in args {
                    walk_e(a, out);
                }
            }
            ExprKind::Binary { lhs, rhs, .. } | ExprKind::Index { base: lhs, index: rhs } => {
                walk_e(lhs, out);
                walk_e(rhs, out);
            }
            ExprKind::Neg(x, _) | ExprKind::Not(x) | ExprKind::BitNot(x, _) | ExprKind::Field { base: x, .. } => {
                walk_e(x, out);
            }
            ExprKind::Try(x, conv) => {
                if let Some(c) = conv.borrow().as_deref() {
                    out.push(c.to_string());
                }
                walk_e(x, out);
            }
            ExprKind::If { cond, then, els } => {
                walk_e(cond, out);
                collect_direct_callees_block(then, out);
                if let Some(eb) = els {
                    collect_direct_callees_block(eb, out);
                }
            }
            ExprKind::Block(b) | ExprKind::TryBlock(b) => collect_direct_callees_block(b, out),
            ExprKind::StructLit { fields, .. } => {
                for (_, v) in fields {
                    walk_e(v, out);
                }
            }
            ExprKind::Variant { args, .. } | ExprKind::VecLit(args) => {
                for a in args {
                    walk_e(a, out);
                }
            }
            ExprKind::Match { scrut, arms } => {
                walk_e(scrut, out);
                for a in arms {
                    walk_e(&a.body, out);
                }
            }
            ExprKind::Is { scrut, .. } => walk_e(scrut, out),
            _ => {}
        }
    }
    for st in &b.stmts {
        match st {
            Stmt::IndexAssign { index, value, .. } => {
                walk_e(index, out);
                walk_e(value, out);
            }
            Stmt::Let { value, .. }
            | Stmt::Var { value, .. }
            | Stmt::LetFields { value, .. }
            | Stmt::SetVar { value, .. }
            | Stmt::Assign { value, .. }
            | Stmt::Expr(value)
            | Stmt::Discard(value)
            | Stmt::Return(value, _) => walk_e(value, out),
            Stmt::While { cond, body, .. } => {
                walk_e(cond, out);
                collect_direct_callees_block(body, out);
            }
            Stmt::LetPair { .. } | Stmt::Break(_) | Stmt::Continue(_) => {}
        }
    }
    if let Some(t) = &b.tail {
        walk_e(t, out);
    }
}

/// Synthesizes `fn main()` that calls `call_expr` and prints its length and elements for the interpreter evaluator.
fn build_eval_main(call_expr: Expr, ret_elem: TableElem) -> FnDef {
    let var = |n: &str| Expr { line: 0, kind: ExprKind::Var(n.to_string()) };
    let lit_i = |v: i64| Expr { line: 0, kind: ExprKind::Int(v, int_site()) };
    let call = |name: &str, args: Vec<Expr>| Expr {
        line: 0,
        kind: ExprKind::Call { name: name.to_string(), args, inst: inst_site() },
    };
    let bin = |op: BinOp, lhs: Expr, rhs: Expr| Expr {
        line: 0,
        kind: ExprKind::Binary { op, lhs: Box::new(lhs), rhs: Box::new(rhs), ty: int_site() },
    };

    let mut stmts = vec![
        Stmt::Let { name: "__r".to_string(), ty: None, value: call_expr, line: 0 },
        Stmt::Let {
            name: "__n".to_string(),
            ty: None,
            value: call(if ret_elem == TableElem::Bytes { "bytes_len" } else { "vec_len" }, vec![var("__r")]),
            line: 0,
        },
        Stmt::Expr(call("print", vec![var("__n")])),
        Stmt::Var { name: "__i".to_string(), ty: None, value: lit_i(0), line: 0 },
    ];

    match ret_elem {
        TableElem::Bytes => {
            stmts.push(Stmt::Expr(call(
                "print",
                vec![call("bytes_cap", vec![var("__r")])],
            )));
            stmts.push(Stmt::While {
                cond: bin(BinOp::Le, bin(BinOp::Add, var("__i"), lit_i(8)), var("__n")),
                body: Block {
                    stmts: vec![
                        Stmt::Expr(call(
                            "print",
                            vec![call("bytes_get_be", vec![var("__r"), var("__i"), lit_i(8)])],
                        )),
                        Stmt::SetVar { name: "__i".to_string(), value: bin(BinOp::Add, var("__i"), lit_i(8)), line: 0 },
                    ],
                    tail: None,
                },
                line: 0,
            });
            stmts.push(Stmt::While {
                cond: bin(BinOp::Lt, var("__i"), var("__n")),
                body: Block {
                    stmts: vec![
                        Stmt::Expr(call(
                            "print",
                            vec![call("widen", vec![call("bytes_get", vec![var("__r"), var("__i")])])],
                        )),
                        Stmt::SetVar { name: "__i".to_string(), value: bin(BinOp::Add, var("__i"), lit_i(1)), line: 0 },
                    ],
                    tail: None,
                },
                line: 0,
            });
        }
        TableElem::Float | TableElem::Int(IntTy::Float) => {
            stmts.push(Stmt::While {
                cond: bin(BinOp::Lt, var("__i"), var("__n")),
                body: Block {
                    stmts: vec![
                        Stmt::Expr(call(
                            "print",
                            vec![call(
                                "float_bits",
                                vec![Expr {
                                    line: 0,
                                    kind: ExprKind::Index { base: Box::new(var("__r")), index: Box::new(var("__i")) },
                                }],
                            )],
                        )),
                        Stmt::SetVar { name: "__i".to_string(), value: bin(BinOp::Add, var("__i"), lit_i(1)), line: 0 },
                    ],
                    tail: None,
                },
                line: 0,
            });
        }
        TableElem::Int(_) => {
            stmts.push(Stmt::While {
                cond: bin(BinOp::Lt, var("__i"), var("__n")),
                body: Block {
                    stmts: vec![
                        Stmt::Expr(call(
                            "print",
                            vec![Expr {
                                line: 0,
                                kind: ExprKind::Index { base: Box::new(var("__r")), index: Box::new(var("__i")) },
                            }],
                        )),
                        Stmt::SetVar { name: "__i".to_string(), value: bin(BinOp::Add, var("__i"), lit_i(1)), line: 0 },
                    ],
                    tail: None,
                },
                line: 0,
            });
        }
    }

    FnDef {
        name: "main".to_string(),
        pkg: String::new(),
        read_default: false,
        tparams: Vec::new(),
        is_pub: true,
        idempotent: false,
        nocancel: false,
        params: Vec::new(),
        ret: None,
        infer_ret: false,
        effects: None,
        body: Block { stmts, tail: None },
        attrs: Vec::new(),
        bodyless: false,
        impl_method: false,
        line: 0,
    }
}

// ================================================================================================
// 3. Static Read-Only Analysis & AST Rewriting
// ================================================================================================

fn is_builtin_arg_readonly(name: &str, arg_idx: usize) -> bool {
    match name {
        "vec_len"
        | "bytes_len"
        | "bytes_get"
        | "bytes_get_i8"
        | "bytes_get_i16"
        | "bytes_get_i32"
        | "bytes_get_i64"
        | "bytes_get_u16"
        | "bytes_get_u32"
        | "bytes_get_u64"
        | "bytes_get_be"
        | "bytes_eq_str"
        | "bytes_hash64"
        | "crc32c"
        | "bytes_parse_float"
        | "str_from_bytes"
        | "path_from_bytes"
        | "raw_line"
        | "slice" => arg_idx == 0,
        "bytes_eq" => arg_idx == 0 || arg_idx == 2,
        "crc32c_update" | "bytes_push_copy" => arg_idx == 1,
        "bytes_copy" => arg_idx == 2,
        _ => false,
    }
}

fn stmt_binds_name(st: &Stmt, name: &str) -> bool {
    match st {
        Stmt::Let { name: n, .. } | Stmt::Var { name: n, .. } => n == name,
        Stmt::LetPair { tx, rx, .. } => tx == name || rx == name,
        Stmt::LetFields { fields, .. } => fields.iter().any(|f| f == name),
        _ => false,
    }
}

fn pat_binds_name(p: &Pat, name: &str) -> bool {
    match p {
        Pat::Wild | Pat::Lit(..) => false,
        Pat::Bind(n) => n == name,
        Pat::Variant { binds, .. } => binds.iter().any(|b| b == name),
        Pat::Or(ps) => ps.iter().any(|sub| pat_binds_name(sub, name)),
        Pat::Nest { subs, .. } => subs.iter().any(|sub| pat_binds_name(sub, name)),
    }
}

/// Conservatively verifies that EVERY occurrence of `var_name` in `stmts` and `tail` (until shadowed)
/// is strictly in a provably read-only position (index read, read-only builtin arg, `borrow` param arg, or `Discard`).
fn is_var_readonly_in_tail(
    var_name: &str,
    stmts: &[Stmt],
    tail: Option<&Expr>,
    fn_map: &HashMap<&str, &FnDef>,
) -> bool {
    for st in stmts {
        let ok = match st {
            Stmt::Let { value, .. }
            | Stmt::Var { value, .. }
            | Stmt::LetPair { value, .. }
            | Stmt::LetFields { value, .. } => expr_uses_readonly(var_name, value, fn_map),
            Stmt::SetVar { name, value, .. } => name != var_name && expr_uses_readonly(var_name, value, fn_map),
            Stmt::Assign { base, value, .. } => base != var_name && expr_uses_readonly(var_name, value, fn_map),
            Stmt::IndexAssign { base, index, value, .. } => {
                base != var_name
                    && expr_uses_readonly(var_name, index, fn_map)
                    && expr_uses_readonly(var_name, value, fn_map)
            }
            Stmt::Expr(e) | Stmt::Discard(e) => {
                matches!(&e.kind, ExprKind::Var(n) if n == var_name) || expr_uses_readonly(var_name, e, fn_map)
            }
            Stmt::Return(e, _) => expr_uses_readonly(var_name, e, fn_map),
            Stmt::While { cond, body, .. } => {
                expr_uses_readonly(var_name, cond, fn_map)
                    && is_var_readonly_in_tail(var_name, &body.stmts, body.tail.as_deref(), fn_map)
            }
            Stmt::Break(_) | Stmt::Continue(_) => true,
        };
        if !ok {
            return false;
        }
        if stmt_binds_name(st, var_name) {
            return true;
        }
    }
    tail.map_or(true, |t| expr_uses_readonly(var_name, t, fn_map))
}

/// True iff `var_name` never appears in a non-read-only position inside `e`.
/// A bare `ExprKind::Var(var_name)` is NOT read-only (it escapes / moves / returns / gets mutated)
/// unless handled directly by its parent (`Index.base` or read-only `Call` arg).
fn expr_uses_readonly(var_name: &str, e: &Expr, fn_map: &HashMap<&str, &FnDef>) -> bool {
    match &e.kind {
        ExprKind::Int(..) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) => true,
        ExprKind::Var(n) => n != var_name,
        ExprKind::Index { base, index } => {
            let base_ok = matches!(&base.kind, ExprKind::Var(n) if n == var_name)
                || expr_uses_readonly(var_name, base, fn_map);
            base_ok && expr_uses_readonly(var_name, index, fn_map)
        }
        ExprKind::Call { name, args, .. } => {
            for (i, a) in args.iter().enumerate() {
                let arg_ro = if let Some(callee) = fn_map.get(name.as_str()) {
                    callee.params.get(i).is_some_and(|p| p.ty.name == "borrow")
                } else {
                    is_builtin_arg_readonly(name, i)
                };
                let ok = if arg_ro && matches!(&a.kind, ExprKind::Var(n) if n == var_name) {
                    true
                } else {
                    expr_uses_readonly(var_name, a, fn_map)
                };
                if !ok {
                    return false;
                }
            }
            true
        }
        ExprKind::Spawn { args, .. } | ExprKind::Variant { args, .. } | ExprKind::VecLit(args) => {
            args.iter().all(|a| expr_uses_readonly(var_name, a, fn_map))
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            expr_uses_readonly(var_name, lhs, fn_map) && expr_uses_readonly(var_name, rhs, fn_map)
        }
        ExprKind::Neg(x, _)
        | ExprKind::Not(x)
        | ExprKind::BitNot(x, _)
        | ExprKind::Try(x, _)
        | ExprKind::Field { base: x, .. }
        | ExprKind::Decode { arg: x, .. }
        | ExprKind::Is { scrut: x, .. } => expr_uses_readonly(var_name, x, fn_map),
        ExprKind::If { cond, then, els } => {
            expr_uses_readonly(var_name, cond, fn_map)
                && is_var_readonly_in_tail(var_name, &then.stmts, then.tail.as_deref(), fn_map)
                && els
                    .as_ref()
                    .map_or(true, |b| is_var_readonly_in_tail(var_name, &b.stmts, b.tail.as_deref(), fn_map))
        }
        ExprKind::Block(b) | ExprKind::TryBlock(b) => {
            is_var_readonly_in_tail(var_name, &b.stmts, b.tail.as_deref(), fn_map)
        }
        ExprKind::Arena { name, budget, block } => {
            budget.as_ref().map_or(true, |b| expr_uses_readonly(var_name, b, fn_map))
                && (name == var_name || is_var_readonly_in_tail(var_name, &block.stmts, block.tail.as_deref(), fn_map))
        }
        ExprKind::With { name, value, body, .. } => {
            expr_uses_readonly(var_name, value, fn_map)
                && (name == var_name || is_var_readonly_in_tail(var_name, &body.stmts, body.tail.as_deref(), fn_map))
        }
        ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => {
            fields.iter().all(|(_, v)| expr_uses_readonly(var_name, v, fn_map))
        }
        ExprKind::Method { recv, args, .. } => {
            expr_uses_readonly(var_name, recv, fn_map) && args.iter().all(|a| expr_uses_readonly(var_name, a, fn_map))
        }
        ExprKind::StaticCall { args, .. } => args.iter().all(|a| expr_uses_readonly(var_name, a, fn_map)),
        ExprKind::Match { scrut, arms } => {
            expr_uses_readonly(var_name, scrut, fn_map)
                && arms
                    .iter()
                    .all(|a: &Arm| pat_binds_name(&a.pat, var_name) || expr_uses_readonly(var_name, &a.body, fn_map))
        }
        ExprKind::Select { arms, .. } => arms.iter().all(|arm| {
            let (head_ok, bound) = match &arm.kind {
                crate::parser::SelectArmKind::Recv { bind, chan } => {
                    (expr_uses_readonly(var_name, chan, fn_map), Some(bind.as_str()))
                }
                crate::parser::SelectArmKind::CtxDone { bind, ctx } => {
                    (expr_uses_readonly(var_name, ctx, fn_map), Some(bind.as_str()))
                }
                crate::parser::SelectArmKind::Send { chan, val } => (
                    expr_uses_readonly(var_name, chan, fn_map) && expr_uses_readonly(var_name, val, fn_map),
                    None,
                ),
                crate::parser::SelectArmKind::After(ms) => (expr_uses_readonly(var_name, ms, fn_map), None),
                crate::parser::SelectArmKind::Default => (true, None),
            };
            head_ok && (bound == Some(var_name) || expr_uses_readonly(var_name, &arm.body, fn_map))
        }),
    }
}

fn insert_stmt_binders(st: &Stmt, shadowed: &mut HashSet<String>) {
    match st {
        Stmt::Let { name, .. } | Stmt::Var { name, .. } => {
            shadowed.insert(name.clone());
        }
        Stmt::LetPair { tx, rx, .. } => {
            shadowed.insert(tx.clone());
            shadowed.insert(rx.clone());
        }
        Stmt::LetFields { fields, .. } => {
            for f in fields {
                shadowed.insert(f.clone());
            }
        }
        _ => {}
    }
}

fn insert_pat_binders(p: &Pat, shadowed: &mut HashSet<String>) {
    match p {
        Pat::Wild | Pat::Lit(..) => {}
        Pat::Bind(n) => {
            if n != "_" {
                shadowed.insert(n.clone());
            }
        }
        Pat::Variant { binds, .. } => {
            for b in binds {
                if b != "_" {
                    shadowed.insert(b.clone());
                }
            }
        }
        Pat::Or(ps) | Pat::Nest { subs: ps, .. } => {
            for sub in ps {
                insert_pat_binders(sub, shadowed);
            }
        }
    }
}

struct TableBuilder {
    tables: Vec<TableData>,
    dedup: HashMap<(TableKind, Vec<u8>), usize>,
    /// `(table_id, elem, is_mut, eff_bytes_cap)` -> synthetic fn name
    fn_intern: HashMap<(usize, TableElem, bool, usize), String>,
    fn_defs: Vec<(String, usize, TableElem, bool, usize)>,
    next_fn_id: usize,
}

impl TableBuilder {
    fn new() -> Self {
        TableBuilder {
            tables: Vec::new(),
            dedup: HashMap::new(),
            fn_intern: HashMap::new(),
            fn_defs: Vec::new(),
            next_fn_id: 0,
        }
    }

    fn intern_table(&mut self, data: TableData) -> usize {
        let key = data.dedup_key();
        if let Some(&id) = self.dedup.get(&key) {
            return id;
        }
        let id = self.tables.len();
        self.tables.push(data);
        self.dedup.insert(key, id);
        id
    }

    fn intern_fn(&mut self, table_id: usize, elem: TableElem, is_mut: bool, bytes_cap: usize) -> String {
        let eff_cap = if is_mut && elem == TableElem::Bytes {
            bytes_cap.max(self.tables[table_id].len())
        } else {
            0
        };
        let key = (table_id, elem, is_mut, eff_cap);
        if let Some(name) = self.fn_intern.get(&key) {
            return name.clone();
        }
        let id = self.next_fn_id;
        self.next_fn_id += 1;
        let name = if is_mut {
            format!("{}{}", RO_MUT_FN_PREFIX, id)
        } else {
            format!("{}{}", RO_FN_PREFIX, id)
        };
        self.fn_intern.insert(key, name.clone());
        self.fn_defs.push((name.clone(), table_id, elem, is_mut, eff_cap));
        name
    }

    fn make_synthetic_fndefs(&self) -> Vec<FnDef> {
        self.fn_defs
            .iter()
            .map(|(name, _, elem, _, _)| FnDef {
                name: name.clone(),
                pkg: String::new(),
                read_default: false,
                tparams: Vec::new(),
                is_pub: false,
                idempotent: false,
                nocancel: false,
                params: Vec::new(),
                ret: Some(elem.caiman_ret_type()),
                infer_ret: false,
                effects: Some(Vec::new()),
                body: elem.dummy_body(),
                attrs: Vec::new(),
                bodyless: false,
                impl_method: false,
                line: 0,
            })
            .collect()
    }

    /// Finalizes `RoPlan`, keeping ONLY tables actually needed by surviving synthetic functions
    /// (skipping `.rodata` arrays for all-zero mutable-only tables, which `rt_alloc`/`rt_bytes_new` zero directly).
    fn finalize(self, surviving_fns: &HashSet<String>) -> RoPlan {
        let mut needed_table_ids: BTreeMap<usize, ()> = BTreeMap::new();
        for (name, tid, _, is_mut, _) in &self.fn_defs {
            if !surviving_fns.contains(name) {
                continue;
            }
            let all_zero = self.tables[*tid].is_all_zero();
            if !(*is_mut && all_zero) {
                needed_table_ids.insert(*tid, ());
            }
        }

        let mut sym_by_tid: HashMap<usize, String> = HashMap::new();
        let mut emitted_tables: Vec<EmittedTable> = Vec::new();
        for (&tid, ()) in &needed_table_ids {
            let seq = emitted_tables.len();
            let data = self.tables[tid].clone();
            let sym = format!("{}{}", data.kind().sym_prefix(), seq);
            sym_by_tid.insert(tid, sym.clone());
            emitted_tables.push(EmittedTable { sym, data });
        }

        let mut fn_specs: HashMap<String, RoFnSpec> = HashMap::new();
        for (name, tid, elem, is_mut, eff_cap) in self.fn_defs {
            if !surviving_fns.contains(&name) {
                continue;
            }
            let d = &self.tables[tid];
            let all_zero = d.is_all_zero();
            let array_sym = if is_mut && all_zero {
                None
            } else {
                sym_by_tid.get(&tid).cloned()
            };
            fn_specs.insert(
                name,
                RoFnSpec {
                    array_sym,
                    c_elem_ty: elem.kind().c_elem_ty(),
                    is_bytes: elem == TableElem::Bytes,
                    is_mut,
                    all_zero,
                    len: d.len(),
                    bytes_cap: eff_cap,
                },
            );
        }

        RoPlan { tables: emitted_tables, fns: fn_specs }
    }
}

/// Runs `@export`-rooted DCE and lowers constant numeric/byte tables to `.rodata` accessors.
/// Called exclusively from `main.rs::emit_lib_one` before MIR lowering / C codegen.
pub fn prepare_lib(prog: &Program) -> (Option<Program>, RoPlan) {
    if !prog.fns.iter().any(|f| f.export_attr().is_some()) {
        return (None, RoPlan::default());
    }
    let pruned = prune_export_reachable(prog);
    let mut work_prog = pruned.unwrap_or_else(|| prog.clone());

    let ctx = ConstCtx::new(&work_prog);
    let mut tb = TableBuilder::new();
    let empty_sh: HashSet<String> = HashSet::new();

    // 1. Discover zero-arg non-@export pure helper functions returning constant numeric Vec or Bytes.
    let mut table_fns: HashMap<String, (usize, TableElem, usize)> = HashMap::new();
    for f in &work_prog.fns {
        if f.export_attr().is_some() || f.foreign_attr().is_some() || !f.params.is_empty() || f.bodyless {
            continue;
        }
        let Some(ret_elem) = f.ret.as_ref().and_then(table_elem_of_type) else {
            continue;
        };
        let evaluated = try_eval_builder_block(&f.body, Some(ret_elem), &ctx, &empty_sh)
            .map(|(_, d, cap)| (d, cap))
            .or_else(|| try_eval_pure_call_via_interp(&f.name, &[], ret_elem, &ctx, &empty_sh));
        if let Some((data, bcap)) = evaluated {
            if data.len() >= 1 && data.len() <= MAX_RO_LEN {
                let tid = tb.intern_table(data);
                table_fns.insert(f.name.clone(), (tid, ret_elem, bcap));
            }
        }
    }

    // 2. Rewrite all function bodies using read-only / mutable analysis and lexical static-shadowing tracking.
    let mut new_fns: Vec<FnDef> = Vec::with_capacity(work_prog.fns.len());
    for f in &work_prog.fns {
        let mut fc = f.clone();
        if let Some(&(tid, elem, bcap)) = table_fns.get(&f.name) {
            // Fallback body if anything still references this helper directly (post-rewrite DCE drops it if unused).
            let mut_fn = tb.intern_fn(tid, elem, true, bcap);
            fc.body = Block {
                stmts: Vec::new(),
                tail: Some(Box::new(Expr {
                    line: f.line,
                    kind: ExprKind::Call { name: mut_fn, args: Vec::new(), inst: inst_site() },
                })),
            };
        } else {
            let ret_elem = f.ret.as_ref().and_then(table_elem_of_type);
            let fn_sh: HashSet<String> = f.params.iter().map(|p| p.name.clone()).collect();
            rewrite_block(&mut fc.body, false, ret_elem, &ctx, &fn_sh, &table_fns, &mut tb);
        }
        new_fns.push(fc);
    }

    // 3. Append synthetic accessor functions and run post-rewrite DCE.
    new_fns.extend(tb.make_synthetic_fndefs());
    work_prog.fns = new_fns;
    if let Some(post) = prune_export_reachable(&work_prog) {
        work_prog = post;
    }

    let surviving: HashSet<String> = work_prog.fns.iter().map(|f| f.name.clone()).collect();
    let plan = tb.finalize(&surviving);
    (Some(work_prog), plan)
}

fn rewrite_block(
    b: &mut Block,
    tail_ro: bool,
    tail_expected: Option<TableElem>,
    ctx: &ConstCtx<'_>,
    shadowed: &HashSet<String>,
    table_fns: &HashMap<String, (usize, TableElem, usize)>,
    tb: &mut TableBuilder,
) {
    // First pass: fold inline constant builder prefixes `var v = init; ops...;` inside this block.
    let old_stmts = std::mem::take(&mut b.stmts);
    let mut pass1_sh = shadowed.clone();
    let mut i = 0;
    while i < old_stmts.len() {
        let folded = try_fold_inline_builder_prefix(
            &old_stmts,
            i,
            b.tail.as_deref(),
            ctx,
            &pass1_sh,
            tb,
        );
        if let Some((new_stmt, next_i)) = folded {
            insert_stmt_binders(&new_stmt, &mut pass1_sh);
            b.stmts.push(new_stmt);
            i = next_i;
            continue;
        }
        insert_stmt_binders(&old_stmts[i], &mut pass1_sh);
        b.stmts.push(old_stmts[i].clone());
        i += 1;
    }

    // Second pass: rewrite each statement and the block tail.
    let tail_snap = b.tail.clone();
    let mut pass2_sh = shadowed.clone();
    let n = b.stmts.len();
    for idx in 0..n {
        let (ro, expected) = match &b.stmts[idx] {
            Stmt::Let { name, ty, .. } => {
                let is_ro = is_var_readonly_in_tail(name, &b.stmts[idx + 1..], tail_snap.as_deref(), &ctx.fn_map);
                (is_ro, ty.as_ref().and_then(table_elem_of_type))
            }
            Stmt::Var { ty, .. } => (false, ty.as_ref().and_then(table_elem_of_type)),
            _ => (false, None),
        };
        match &mut b.stmts[idx] {
            Stmt::Let { value, .. } | Stmt::Var { value, .. } => {
                rewrite_expr(value, ro, expected, ctx, &pass2_sh, table_fns, tb);
            }
            Stmt::IndexAssign { index, value, .. } => {
                rewrite_expr(index, false, None, ctx, &pass2_sh, table_fns, tb);
                rewrite_expr(value, false, None, ctx, &pass2_sh, table_fns, tb);
            }
            Stmt::LetPair { value, .. }
            | Stmt::LetFields { value, .. }
            | Stmt::SetVar { value, .. }
            | Stmt::Assign { value, .. }
            | Stmt::Expr(value)
            | Stmt::Discard(value)
            | Stmt::Return(value, _) => {
                rewrite_expr(value, false, None, ctx, &pass2_sh, table_fns, tb);
            }
            Stmt::While { cond, body, .. } => {
                rewrite_expr(cond, false, None, ctx, &pass2_sh, table_fns, tb);
                rewrite_block(body, false, None, ctx, &pass2_sh, table_fns, tb);
            }
            Stmt::Break(_) | Stmt::Continue(_) => {}
        }
        insert_stmt_binders(&b.stmts[idx], &mut pass2_sh);
    }
    if let Some(tail) = b.tail.as_deref_mut() {
        rewrite_expr(tail, tail_ro, tail_expected, ctx, &pass2_sh, table_fns, tb);
    }
}

/// Folds a statement prefix `(let|var) v [: T] = <init>; <const_op_on_v>+` inside a block.
fn try_fold_inline_builder_prefix(
    stmts: &[Stmt],
    start: usize,
    tail: Option<&Expr>,
    ctx: &ConstCtx<'_>,
    shadowed: &HashSet<String>,
    tb: &mut TableBuilder,
) -> Option<(Stmt, usize)> {
    let (is_var, var_name, ty_ast, init_expr, line) = match &stmts[start] {
        Stmt::Let { name, ty, value, line } => (false, name.as_str(), ty.clone(), value, *line),
        Stmt::Var { name, ty, value, line } => (true, name.as_str(), ty.clone(), value, *line),
        _ => return None,
    };
    let ty_ann = ty_ast.as_ref().and_then(table_elem_of_type);
    let mut state = start_builder(init_expr, ty_ann, ctx, shadowed)?;
    let mut step_sh = shadowed.clone();
    step_sh.insert(var_name.to_string());
    let mut end = start + 1;
    while end < stmts.len() && step_builder(&mut state, var_name, &stmts[end], ctx, &step_sh) {
        end += 1;
    }
    // Require at least 1 folded builder op; standalone initializers are handled by `rewrite_expr`.
    if end == start + 1 {
        return None;
    }
    let (elem, data, bcap) = finish_builder(state)?;
    let tid = tb.intern_table(data);
    let is_ro = is_var_readonly_in_tail(var_name, &stmts[end..], tail, &ctx.fn_map);
    let fn_name = tb.intern_fn(tid, elem, !is_ro, bcap);
    let call = Expr {
        line,
        kind: ExprKind::Call { name: fn_name, args: Vec::new(), inst: inst_site() },
    };
    let stmt = if is_ro || !is_var {
        Stmt::Let { name: var_name.to_string(), ty: ty_ast, value: call, line }
    } else {
        Stmt::Var { name: var_name.to_string(), ty: ty_ast, value: call, line }
    };
    Some((stmt, end))
}

fn rewrite_expr(
    e: &mut Expr,
    read_only: bool,
    expected: Option<TableElem>,
    ctx: &ConstCtx<'_>,
    shadowed: &HashSet<String>,
    table_fns: &HashMap<String, (usize, TableElem, usize)>,
    tb: &mut TableBuilder,
) {
    let line = e.line;

    // 1. Propagate read_only / expected into control-flow tails.
    match &mut e.kind {
        ExprKind::If { cond, then, els } => {
            rewrite_expr(cond, false, None, ctx, shadowed, table_fns, tb);
            rewrite_block(then, read_only, expected, ctx, shadowed, table_fns, tb);
            if let Some(eb) = els {
                rewrite_block(eb, read_only, expected, ctx, shadowed, table_fns, tb);
            }
            return;
        }
        ExprKind::Match { scrut, arms } => {
            rewrite_expr(scrut, false, None, ctx, shadowed, table_fns, tb);
            for arm in arms {
                let mut arm_sh = shadowed.clone();
                insert_pat_binders(&arm.pat, &mut arm_sh);
                rewrite_expr(&mut arm.body, read_only, expected, ctx, &arm_sh, table_fns, tb);
            }
            return;
        }
        ExprKind::Block(b) => {
            if let Some((elem, data, bcap)) = try_eval_builder_block(b, expected, ctx, shadowed) {
                let tid = tb.intern_table(data);
                let fn_name = tb.intern_fn(tid, elem, !read_only, bcap);
                e.kind = ExprKind::Call { name: fn_name, args: Vec::new(), inst: inst_site() };
                return;
            }
            rewrite_block(b, read_only, expected, ctx, shadowed, table_fns, tb);
            return;
        }
        _ => {}
    }

    // 2. Call to a recognized zero-arg constant table helper function.
    // Function calls resolve in the function namespace (not shadowed by local variables).
    if let ExprKind::Call { name, args, .. } = &e.kind {
        if args.is_empty() {
            if let Some(&(tid, elem, bcap)) = table_fns.get(name.as_str()) {
                let fn_name = tb.intern_fn(tid, elem, !read_only, bcap);
                e.kind = ExprKind::Call { name: fn_name, args: Vec::new(), inst: inst_site() };
                return;
            }
        }
    }

    // 3. Direct AST constant table expression (`VecLit`, `vec_fill`, `bytes_from_str`, or read-only `bytes_new(N)`).
    if let Some((elem, data, bcap)) = try_eval_direct_table_expr(e, expected, ctx, shadowed) {
        let tid = tb.intern_table(data);
        let fn_name = tb.intern_fn(tid, elem, !read_only, bcap);
        e.kind = ExprKind::Call { name: fn_name, args: Vec::new(), inst: inst_site() };
        return;
    }
    if read_only {
        if let ExprKind::Call { name, args, .. } = &e.kind {
            if name == "bytes_new" && !ctx.is_user_fn(name) && args.len() == 1 {
                if let Some(ConstVal::Int(n, _)) = eval_const_scalar(&args[0], ctx, shadowed) {
                    if n >= 1 && n <= MAX_RO_LEN as i128 {
                        let nu = n as usize;
                        let tid = tb.intern_table(TableData::Bytes(vec![0u8; nu]));
                        let fn_name = tb.intern_fn(tid, TableElem::Bytes, false, nu);
                        e.kind = ExprKind::Call { name: fn_name, args: Vec::new(), inst: inst_site() };
                        return;
                    }
                }
            }
        }
    }

    // 4. Pure user function call with all-constant args returning `Vec[num]` or `Bytes` (e.g. `bytes_from_hex("...")`).
    if let ExprKind::Call { name, args, .. } = &e.kind {
        if !args.is_empty() {
            if let Some(callee) = ctx.fn_map.get(name.as_str()) {
                if callee.export_attr().is_none() {
                    if let Some(ret_elem) = callee.ret.as_ref().and_then(table_elem_of_type) {
                        if let Some((data, bcap)) = try_eval_pure_call_via_interp(name, args, ret_elem, ctx, shadowed) {
                            let tid = tb.intern_table(data);
                            let fn_name = tb.intern_fn(tid, ret_elem, !read_only, bcap);
                            e.kind = ExprKind::Call { name: fn_name, args: Vec::new(), inst: inst_site() };
                            let _ = line;
                            return;
                        }
                    }
                }
            }
        }
    }

    // 5. Recurse into sub-expressions, marking direct read-only rvalue slots.
    match &mut e.kind {
        ExprKind::Index { base, index } => {
            rewrite_expr(base, true, None, ctx, shadowed, table_fns, tb);
            rewrite_expr(index, false, None, ctx, shadowed, table_fns, tb);
        }
        ExprKind::Call { name, args, .. } => {
            let callee = ctx.fn_map.get(name.as_str()).copied();
            for (i, a) in args.iter_mut().enumerate() {
                let (arg_ro, arg_exp) = if let Some(c) = callee {
                    let p = c.params.get(i);
                    (
                        p.is_some_and(|p| p.ty.name == "borrow"),
                        p.and_then(|p| table_elem_of_type(&p.ty)),
                    )
                } else {
                    (is_builtin_arg_readonly(name, i), None)
                };
                rewrite_expr(a, arg_ro, arg_exp, ctx, shadowed, table_fns, tb);
            }
        }
        ExprKind::Spawn { args, .. }
        | ExprKind::Variant { args, .. }
        | ExprKind::StaticCall { args, .. }
        | ExprKind::VecLit(args) => {
            for a in args {
                rewrite_expr(a, false, None, ctx, shadowed, table_fns, tb);
            }
        }
        ExprKind::Method { recv, args, .. } => {
            rewrite_expr(recv, false, None, ctx, shadowed, table_fns, tb);
            for a in args {
                rewrite_expr(a, false, None, ctx, shadowed, table_fns, tb);
            }
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            rewrite_expr(lhs, false, None, ctx, shadowed, table_fns, tb);
            rewrite_expr(rhs, false, None, ctx, shadowed, table_fns, tb);
        }
        ExprKind::Neg(x, _)
        | ExprKind::Not(x)
        | ExprKind::BitNot(x, _)
        | ExprKind::Try(x, _)
        | ExprKind::Field { base: x, .. }
        | ExprKind::Decode { arg: x, .. }
        | ExprKind::Is { scrut: x, .. } => rewrite_expr(x, false, None, ctx, shadowed, table_fns, tb),
        ExprKind::TryBlock(b) => rewrite_block(b, false, None, ctx, shadowed, table_fns, tb),
        ExprKind::Arena { name, budget, block } => {
            if let Some(b) = budget {
                rewrite_expr(b, false, None, ctx, shadowed, table_fns, tb);
            }
            let mut blk_sh = shadowed.clone();
            blk_sh.insert(name.clone());
            rewrite_block(block, false, None, ctx, &blk_sh, table_fns, tb);
        }
        ExprKind::With { name, value, body, .. } => {
            rewrite_expr(value, false, None, ctx, shadowed, table_fns, tb);
            let mut body_sh = shadowed.clone();
            body_sh.insert(name.clone());
            rewrite_block(body, false, None, ctx, &body_sh, table_fns, tb);
        }
        ExprKind::StructLit { fields, .. } | ExprKind::NewIn { fields, .. } => {
            for (_, v) in fields {
                rewrite_expr(v, false, None, ctx, shadowed, table_fns, tb);
            }
        }
        ExprKind::Select { arms, .. } => {
            for arm in arms {
                let mut sh = shadowed.clone();
                match &mut arm.kind {
                    crate::parser::SelectArmKind::Recv { bind, chan } => {
                        rewrite_expr(chan, false, None, ctx, shadowed, table_fns, tb);
                        sh.insert(bind.clone());
                    }
                    crate::parser::SelectArmKind::CtxDone { bind, ctx: arm_ctx } => {
                        rewrite_expr(arm_ctx, false, None, ctx, shadowed, table_fns, tb);
                        sh.insert(bind.clone());
                    }
                    crate::parser::SelectArmKind::Send { chan, val } => {
                        rewrite_expr(chan, false, None, ctx, shadowed, table_fns, tb);
                        rewrite_expr(val, false, None, ctx, shadowed, table_fns, tb);
                    }
                    crate::parser::SelectArmKind::After(ms) => {
                        rewrite_expr(ms, false, None, ctx, shadowed, table_fns, tb);
                    }
                    crate::parser::SelectArmKind::Default => {}
                }
                rewrite_expr(&mut arm.body, false, None, ctx, &sh, table_fns, tb);
            }
        }
        ExprKind::Int(..)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Bool(_)
        | ExprKind::Var(_)
        | ExprKind::If { .. }
        | ExprKind::Match { .. }
        | ExprKind::Block(_) => {}
    }
}

// ================================================================================================
// 4. Library Runtime Trimming (Freestanding Synchronous Runtime + Full Runtime Patcher)
// ================================================================================================

const RAW_RT_POOL: &str = include_str!("../../runtime/rt_pool.h");
const RAW_RT_STATS: &str = include_str!("../../runtime/rt_stats.h");
const RAW_RT_HDR: &str = include_str!("../../runtime/rt_hdr.h");
const RAW_RT_TEXT: &str = include_str!("../../runtime/rt_text.h");
const RAW_RT_BYTES: &str = include_str!("../../runtime/rt_bytes.h");
const RAW_RT_ARENA: &str = include_str!("../../runtime/rt_arena.h");
const RAW_RT_CRC: &str = include_str!("../../runtime/rt_crc.h");

/// Symbols whose presence in user C (outside `export_wrappers` and `dispatch`) disqualifies
/// the compact freestanding synchronous runtime.
const NON_FREESTANDING_RT_SYMS: &[&str] = &[
    "rt_file_",
    "rt_dir_",
    "rt_path_",
    "rt_tcp_",
    "rt_net_",
    "rt_stdin_",
    "rt_chan_",
    "rt_send",
    "rt_recv",
    "rt_spawn",
    "rt_race",
    "rt_yield",
    "rt_cancel",
    "rt_detach",
    "rt_result_",
    "rt_slot_",
    "rt_begin_unwind",
    "rt_host_close",
    "rt_disk_",
    "rt_pclean",
    "rt_uwq",
    "rt_uw_new",
    "rt_uwtab",
    "rt_tick",
    "rt_forced",
    "rt_join_check",
    "rt_block_join",
    "rt_push_child",
    "rt_task_done",
    "rt_task_hold",
    "rt_th(",
    "rt_hnum",
    "rt_cnum",
    "rt_has_room",
    "rt_trace_full",
    "rt_os_cause_of",
    "rt_wall_clock",
    "rt_monotonic",
    "rt_now",
    "rt_runtime_stat",
    "rt_stat_get",
    "rt_sim_",
    "rt_bench",
    "rt_tc_",
    "rt_frame_alloc",
    "rt_frame_free",
    "rt_step_dispatch",
    "rt_frame_drop",
    "rt_frame_enter",
    "rt_term_signal",
];

/// Returns true when the library can use the compact freestanding synchronous runtime
/// (and therefore also omit unused `rt_step_dispatch`/`rt_frame_drop`/`rt_uwtab`/`rt_uw_new`).
pub fn can_use_freestanding_runtime(freestanding_flags_ok: bool, user_without_wrappers: &str) -> bool {
    if !freestanding_flags_ok {
        return false;
    }
    !NON_FREESTANDING_RT_SYMS.iter().any(|s| user_without_wrappers.contains(s))
}

/// Compacts repetitive `lib_mode` C boilerplate (`#line` directives, checked shifts/overflow,
/// wrapping arithmetic, vec bounds checks, `INT64_C(small)`, and redundant operator spaces).
/// Preserves exact C11 semantics, error messages, and `-O2` codegen.
pub fn compact_lib_user_c(user: &str) -> String {
    let mut out = String::with_capacity(user.len());
    for line in user.lines() {
        let t = line.trim();
        if t.starts_with("#line ") {
            continue;
        }
        if t.starts_with('#') {
            out.push_str(t);
            out.push('\n');
            continue;
        }
        let rewritten = rewrite_lib_c_line(t);
        out.push_str(&compact_c_line_spaces(&rewritten));
        out.push('\n');
    }
    out
}

fn strip_small_int64_c(s: &str) -> String {
    let bytes = s.as_bytes();
    let needle = b"INT64_C(";
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let mut in_str = false;
    let mut in_char = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            out.push(b as char);
            if b == b'\\' && i + 1 < bytes.len() {
                i += 1;
                out.push(bytes[i] as char);
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if in_char {
            out.push(b as char);
            if b == b'\\' && i + 1 < bytes.len() {
                i += 1;
                out.push(bytes[i] as char);
            } else if b == b'\'' {
                in_char = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            out.push('"');
            i += 1;
            continue;
        }
        if b == b'\'' {
            in_char = true;
            out.push('\'');
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            out.push_str("/*");
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                out.push(bytes[i] as char);
                i += 1;
            }
            if i + 1 < bytes.len() {
                out.push_str("*/");
                i += 2;
            }
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            out.push_str(&s[i..]);
            break;
        }
        if bytes[i..].starts_with(needle) && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_')) {
            let start = i + needle.len();
            if let Some(rel_end) = s[start..].find(')') {
                let inner = &s[start..start + rel_end];
                if let Ok(v) = inner.parse::<i64>() {
                    if v > i64::MIN {
                        out.push_str(inner);
                        out.push_str("LL");
                        i = start + rel_end + 1;
                        continue;
                    }
                }
            }
        }
        out.push(b as char);
        i += 1;
    }
    out
}

/// Finds the first semicolon at top-level (paren/brace depth 0, outside quotes/comments) in `s`.
fn find_top_level_semicolon(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut depth = 0usize;
    let mut in_str = false;
    let mut in_char = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
        } else if in_char {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'\'' {
                in_char = false;
            }
        } else if b == b'"' {
            in_str = true;
        } else if b == b'\'' {
            in_char = true;
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i += 2;
            continue;
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            return None;
        } else if b == b'(' || b == b'{' || b == b'[' {
            depth += 1;
        } else if b == b')' || b == b'}' || b == b']' {
            depth = depth.saturating_sub(1);
        } else if b == b';' && depth == 0 {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn find_matching_paren(s: &str, open_pos: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.get(open_pos) != Some(&b'(') {
        return None;
    }
    let mut depth = 0usize;
    let mut i = open_pos;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn split_top_level_args(s: &str) -> Vec<&str> {
    let bytes = s.as_bytes();
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                parts.push(s[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(s[start..].trim());
    parts
}

fn rewrite_lib_c_line(line: &str) -> String {
    let s = strip_small_int64_c(line);
    // 1. Checked 64-bit shifts:
    // `{ int64_t c_ = (int64_t)(B); if (c_ < 0 || c_ >= 64) rt_fail_s("shift out of range"); DST = (int64_t)((uint64_t)(A) << c_); }`
    // `{ int64_t c_ = (int64_t)(B); if (c_ < 0 || c_ >= 64) rt_fail_s("shift out of range"); DST = (int64_t)(A >> c_); }`
    if let Some(rest) = s.strip_prefix("{ int64_t c_ = (int64_t)(") {
        if let Some(close_b) = find_matching_paren(&s, "{ int64_t c_ = (int64_t)".len()) {
            let b_expr = &s["{ int64_t c_ = (int64_t)(".len()..close_b];
            let after_b = &s[close_b + 1..];
            let mid = "; if (c_ < 0 || c_ >= 64) rt_fail_s(\"shift out of range\"); ";
            if let Some(assign) = after_b.strip_prefix(mid) {
                if let Some((dst, rhs)) = assign.split_once(" = (int64_t)(") {
                    if let Some(a_shl) = rhs.strip_prefix("(uint64_t)(").and_then(|r| r.strip_suffix(") << c_); }")) {
                        return format!("{}=rt_shl64({},{});", dst.trim(), a_shl.trim(), b_expr.trim());
                    }
                    if let Some(a_shr) = rhs.strip_suffix(" >> c_); }") {
                        return format!("{}=rt_shr64({},{});", dst.trim(), a_shr.trim(), b_expr.trim());
                    }
                }
            }
            let _ = rest;
        }
    }
    // 2. Checked 64-bit overflow arithmetic:
    // `{ int64_t r_; if (__builtin_{add,sub,mul}_overflow(A, B, &r_)) rt_fail_s("integer overflow"); DST = r_; }`
    for (bi, helper) in [
        ("{ int64_t r_; if (__builtin_add_overflow(", "rt_addo"),
        ("{ int64_t r_; if (__builtin_sub_overflow(", "rt_subo"),
        ("{ int64_t r_; if (__builtin_mul_overflow(", "rt_mulo"),
    ] {
        if s.starts_with(bi) {
            if let Some(close_p) = find_matching_paren(&s, bi.len() - 1) {
                let inner = &s[bi.len()..close_p];
                let after = &s[close_p + 1..];
                if let Some(rest) = after.strip_prefix(") rt_fail_s(\"integer overflow\"); ") {
                    if let Some(dst) = rest.strip_suffix(" = r_; }") {
                        let args = split_top_level_args(inner);
                        if args.len() == 3 && args[2] == "&r_" {
                            let a = args[0].strip_prefix("(int64_t)").unwrap_or(args[0]).trim();
                            let b = args[1].trim();
                            return format!("{}={}({},{});", dst.trim(), helper, a, b);
                        }
                    }
                }
            }
        }
    }
    // 3. Wrapping 64-bit arithmetic:
    // `DST = (int64_t)((uint64_t)(A) {+,-,*} (uint64_t)(B));`
    if let Some((dst, rhs)) = s.split_once(" = (int64_t)((uint64_t)(") {
        if let Some(body) = rhs.strip_suffix("));") {
            let full_open = dst.len() + " = (int64_t)((uint64_t)".len();
            if let Some(close_a) = find_matching_paren(&s, full_open) {
                let a = &s[full_open + 1..close_a];
                let rem = &s[close_a + 1..s.len() - 3];
                for (op, mac) in [
                    (" + (uint64_t)(", "RT_WA"),
                    (" - (uint64_t)(", "RT_WS"),
                    (" * (uint64_t)(", "RT_WM"),
                ] {
                    if let Some(b) = rem.strip_prefix(op) {
                        let _ = body;
                        return format!("{}={}({},{});", dst.trim(), mac, a.trim(), b.trim());
                    }
                }
            }
        }
    }
    // 4. Vec bounds check:
    // `if ((uint64_t)IV >= (uint64_t)BASE.len) rt_vec_oob("NAME", BASE.len, IV);`
    if let Some(rest) = s.strip_prefix("if ((uint64_t)") {
        if let Some((iv, after_iv)) = rest.split_once(" >= (uint64_t)") {
            if let Some((base, after_base)) = after_iv.split_once(".len) rt_vec_oob(\"") {
                if let Some((name, tail)) = after_base.split_once("\", ") {
                    let expect = format!("{}.len, {});", base, iv);
                    if tail == expect {
                        return format!("RT_VC({},{},\"{}\");", base, iv, name);
                    }
                }
            }
        }
    }
    // 5. Any single-line unbraced `if (...) stmt1; stmt2;` (such as `vec_push` or `div_guard`)
    // triggers GCC `-Wmisleading-indentation` under `-Wall -Werror`: wrap `stmt1;` in `{...}`.
    if let Some(open_p) = s
        .strip_prefix("if (")
        .map(|_| 3usize)
        .or_else(|| s.strip_prefix("if(").map(|_| 2usize))
    {
        if let Some(close_cond) = find_matching_paren(&s, open_p) {
            let after = s[close_cond + 1..].trim_start();
            if !after.starts_with('{') {
                if let Some(semi) = find_top_level_semicolon(after) {
                    let rest = after[semi + 1..].trim();
                    if !rest.is_empty() {
                        return format!(
                            "{}{{{}}}{}",
                            &s[..close_cond + 1],
                            after[..semi + 1].trim(),
                            rest
                        );
                    }
                }
            }
        }
    }
    s
}

/// Removes unnecessary spaces inside a single non-preprocessor C line while preserving strings,
/// char literals, comments, adjacent tokens, and operators that could merge (`--`, `++`, `/*`, `//`).
fn compact_c_line_spaces(s: &str) -> String {
    let b = s.as_bytes();
    let n = b.len();
    let mut out = String::with_capacity(n);
    let mut i = 0;
    let mut in_str = false;
    let mut in_char = false;
    let is_id = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    while i < n {
        let c = b[i];
        if in_str {
            out.push(c as char);
            if c == b'\\' && i + 1 < n {
                i += 1;
                out.push(b[i] as char);
            } else if c == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if in_char {
            out.push(c as char);
            if c == b'\\' && i + 1 < n {
                i += 1;
                out.push(b[i] as char);
            } else if c == b'\'' {
                in_char = false;
            }
            i += 1;
            continue;
        }
        if c == b'"' {
            in_str = true;
            out.push('"');
            i += 1;
            continue;
        }
        if c == b'\'' {
            in_char = true;
            out.push('\'');
            i += 1;
            continue;
        }
        if c == b'/' && i + 1 < n && b[i + 1] == b'*' {
            if out.as_bytes().last() == Some(&b'/') {
                out.push(' ');
            }
            out.push_str("/*");
            i += 2;
            while i + 1 < n && !(b[i] == b'*' && b[i + 1] == b'/') {
                out.push(b[i] as char);
                i += 1;
            }
            if i + 1 < n {
                out.push_str("*/");
                i += 2;
            }
            continue;
        }
        if c == b'/' && i + 1 < n && b[i + 1] == b'/' {
            if out.as_bytes().last() == Some(&b'/') {
                out.push(' ');
            }
            out.push_str(&s[i..]);
            break;
        }
        if c == b' ' {
            let prev = out.as_bytes().last().copied();
            let next = b.get(i + 1).copied();
            let keep = match (prev, next) {
                (None, _) | (_, None) => false,
                (Some(p), Some(q)) => {
                    (is_id(p) && is_id(q))
                        || (p == b'-' && q == b'-')
                        || (p == b'+' && q == b'+')
                        || (p == b'/' && (q == b'*' || q == b'/'))
                        || (p == b'*' && q == b'/')
                        || (p == b'<' && q == b'<')
                        || (p == b'>' && q == b'>')
                        || (p == b'&' && q == b'&')
                        || (p == b'|' && q == b'|')
                        || (p == b'=' && q == b'=')
                        || (p == b'!' && q == b'=')
                        || (p == b'<' && q == b'=')
                        || (p == b'>' && q == b'=')
                        || (p == b'-' && q == b'>')
                        || (p == b'-' && q == b'=')
                        || (p == b'+' && q == b'=')
                        || (p == b'*' && q == b'=')
                        || (p == b'/' && q == b'=')
                        || (p == b'%' && q == b'=')
                        || (p == b'&' && q == b'=')
                        || (p == b'|' && q == b'=')
                        || (p == b'^' && q == b'=')
                }
            };
            if keep {
                out.push(' ');
            }
            i += 1;
            continue;
        }
        out.push(c as char);
        i += 1;
    }
    out
}

/// Builds the complete `lib_mode` runtime text (either compact freestanding or patched full runtime),
/// including the `.rodata` preamble, `cm_is_rodata_ptr` hooks in `rt_free_block`/`rt_bytes_free`/`rt_vec_grow`,
/// optional compact lib arithmetic helpers, and the `__cm_lib_stats_dtor` destructor for `CAIMAN_STATS=1`.
pub fn prepare_lib_runtime(
    use_freestanding: bool,
    uses_be: bool,
    user_without_wrappers: &str,
    user_all: &str,
    bytes_fast_subs: &[(&str, &str)],
    ro_preamble: &str,
    full_rt: impl FnOnce() -> String,
) -> String {
    let mut rt = if use_freestanding {
        let uses_arena = user_without_wrappers.contains("rt_arena_")
            || user_without_wrappers.contains("rt_bytes_new_in")
            || user_without_wrappers.contains("rt_cell_");
        let uses_crc = user_without_wrappers.contains("rt_crc32c");
        build_freestanding_runtime(uses_be, uses_arena, uses_crc, user_all, bytes_fast_subs, ro_preamble)
    } else {
        patch_full_lib_runtime(full_rt(), ro_preamble)
    };
    append_lib_compact_helpers(&mut rt, user_all);
    rt
}

fn append_lib_compact_helpers(rt: &mut String, user_all: &str) {
    if user_all.contains("rt_shl64(") {
        rt.push_str("static inline int64_t rt_shl64(int64_t a,int64_t c){if(c<0||c>=64)rt_fail_s(\"shift out of range\");return(int64_t)((uint64_t)a<<c);}\n");
    }
    if user_all.contains("rt_shr64(") {
        rt.push_str("static inline int64_t rt_shr64(int64_t a,int64_t c){if(c<0||c>=64)rt_fail_s(\"shift out of range\");return a>>c;}\n");
    }
    if user_all.contains("rt_addo(") {
        rt.push_str("static inline int64_t rt_addo(int64_t a,int64_t b){int64_t r;if(__builtin_add_overflow(a,b,&r))rt_fail_s(\"integer overflow\");return r;}\n");
    }
    if user_all.contains("rt_subo(") {
        rt.push_str("static inline int64_t rt_subo(int64_t a,int64_t b){int64_t r;if(__builtin_sub_overflow(a,b,&r))rt_fail_s(\"integer overflow\");return r;}\n");
    }
    if user_all.contains("rt_mulo(") {
        rt.push_str("static inline int64_t rt_mulo(int64_t a,int64_t b){int64_t r;if(__builtin_mul_overflow(a,b,&r))rt_fail_s(\"integer overflow\");return r;}\n");
    }
    if user_all.contains("RT_WA(") {
        rt.push_str("#define RT_WA(a,b) ((int64_t)((uint64_t)(a)+(uint64_t)(b)))\n");
    }
    if user_all.contains("RT_WS(") {
        rt.push_str("#define RT_WS(a,b) ((int64_t)((uint64_t)(a)-(uint64_t)(b)))\n");
    }
    if user_all.contains("RT_WM(") {
        rt.push_str("#define RT_WM(a,b) ((int64_t)((uint64_t)(a)*(uint64_t)(b)))\n");
    }
    if user_all.contains("RT_VC(") {
        rt.push_str("#define RT_VC(v,i,nm) if((uint64_t)(i)>=(uint64_t)(v).len)rt_vec_oob(nm,(v).len,(i))\n");
    }
}

/// Strips profile-only branches while optionally preserving `// core: id=...` marker lines
/// so `split_core_items` can tree-shake unreferenced runtime functions in freestanding library mode.
fn strip_profile_branches_opt(src: &str, keep_core_markers: bool) -> String {
    const PROFILE_MACROS: [&str; 3] = ["RT_ALLOC_PROFILE", "RT_PROFILER", "RT_DEBUG_HEAP"];
    struct Cond {
        profile_macro: bool,
        dropped: bool,
    }
    let mut out = String::with_capacity(src.len());
    let mut stack: Vec<Cond> = Vec::new();
    for l in src.lines() {
        let t = l.trim();
        let dropped_here = stack.iter().any(|c| c.dropped);
        let mut profile_directive = false;
        if let Some(m) = t.strip_prefix("#ifdef ").or_else(|| t.strip_prefix("#ifndef ")) {
            let negated = t.starts_with("#ifndef ");
            let profile_macro = PROFILE_MACROS.contains(&m.trim());
            let dropped = profile_macro && !negated;
            stack.push(Cond { profile_macro, dropped });
            profile_directive = profile_macro;
        } else if t.starts_with("#if ") || t.starts_with("#if(") {
            stack.push(Cond { profile_macro: false, dropped: false });
        } else if t == "#else" {
            if let Some(c) = stack.last_mut() {
                if c.profile_macro {
                    c.dropped = !c.dropped;
                    profile_directive = true;
                }
            }
        } else if t == "#endif" {
            if let Some(c) = stack.pop() {
                profile_directive = c.profile_macro;
            }
        }
        let is_core = keep_core_markers && t.starts_with("// core: id=");
        if (!t.starts_with("//") || is_core) && !dropped_here && !profile_directive {
            out.push_str(l);
            out.push('\n');
        }
    }
    out
}

fn strip_profile_branches(src: &str) -> String {
    strip_profile_branches_opt(src, false)
}

enum RtItem {
    Raw(String),
    CoreFn { name: String, body: String },
}

fn split_core_items(src: &str) -> Vec<RtItem> {
    let lines: Vec<&str> = src.lines().collect();
    let mut items = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let t = lines[i].trim();
        if let Some(rest) = t.strip_prefix("// core: id=") {
            let id = rest.split_whitespace().next().unwrap_or("");
            if let Some(fn_name) = id.rsplit('.').next() {
                let mut body = String::new();
                i += 1;
                let mut saw_open = false;
                let mut depth: i32 = 0;
                while i < lines.len() {
                    let l = lines[i];
                    body.push_str(l);
                    body.push('\n');
                    // Track brace depth ignoring string/char literals and `/* ... */` comments on the line.
                    let lb = l.as_bytes();
                    let mut j = 0;
                    let mut in_s = false;
                    let mut in_c = false;
                    while j < lb.len() {
                        if in_s {
                            if lb[j] == b'\\' {
                                j += 2;
                                continue;
                            }
                            if lb[j] == b'"' {
                                in_s = false;
                            }
                        } else if in_c {
                            if lb[j] == b'\\' {
                                j += 2;
                                continue;
                            }
                            if lb[j] == b'\'' {
                                in_c = false;
                            }
                        } else if lb[j] == b'"' {
                            in_s = true;
                        } else if lb[j] == b'\'' {
                            in_c = true;
                        } else if lb[j] == b'/' && j + 1 < lb.len() && lb[j + 1] == b'*' {
                            j += 2;
                            while j + 1 < lb.len() && !(lb[j] == b'*' && lb[j + 1] == b'/') {
                                j += 1;
                            }
                            j += 1;
                        } else if lb[j] == b'{' {
                            saw_open = true;
                            depth += 1;
                        } else if lb[j] == b'}' {
                            depth -= 1;
                        }
                        j += 1;
                    }
                    i += 1;
                    if saw_open && depth <= 0 {
                        break;
                    }
                }
                items.push(RtItem::CoreFn { name: fn_name.to_string(), body });
                continue;
            }
        }
        items.push(RtItem::Raw(format!("{}\n", lines[i])));
        i += 1;
    }
    items
}

fn collect_idents_into(src: &str, out: &mut HashSet<String>) {
    for tok in src.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
        if !tok.is_empty() {
            out.insert(tok.to_string());
        }
    }
}

fn filter_core_headers_uncompacted(header_groups: Vec<Vec<RtItem>>, seeds: &HashSet<String>) -> Vec<String> {
    let mut live = seeds.clone();
    for grp in &header_groups {
        for it in grp {
            if let RtItem::Raw(r) = it {
                collect_idents_into(r, &mut live);
            }
        }
    }
    loop {
        let before = live.len();
        for grp in &header_groups {
            for it in grp {
                if let RtItem::CoreFn { name, body } = it {
                    if live.contains(name) {
                        collect_idents_into(body, &mut live);
                    }
                }
            }
        }
        if live.len() == before {
            break;
        }
    }
    header_groups
        .into_iter()
        .map(|grp| {
            let mut s = String::new();
            for it in grp {
                match it {
                    RtItem::Raw(r) => s.push_str(&r),
                    RtItem::CoreFn { name, body } => {
                        if live.contains(&name) {
                            s.push_str(&body);
                        }
                    }
                }
            }
            s
        })
        .collect()
}

/// Strips `/* ... */` and `// ...` comments (respecting string/char literals and preprocessor lines)
/// and collapses leading indentation / blank lines so the embedded freestanding runtime stays compact.
fn compact_c_source(src: &str) -> String {
    let bytes = src.as_bytes();
    let n = bytes.len();
    let mut stripped = String::with_capacity(n);
    let mut i = 0;
    let mut in_str = false;
    let mut in_char = false;
    while i < n {
        let b = bytes[i];
        if in_str {
            stripped.push(b as char);
            if b == b'\\' && i + 1 < n {
                i += 1;
                stripped.push(bytes[i] as char);
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
        } else if in_char {
            stripped.push(b as char);
            if b == b'\\' && i + 1 < n {
                i += 1;
                stripped.push(bytes[i] as char);
            } else if b == b'\'' {
                in_char = false;
            }
            i += 1;
        } else if b == b'"' {
            in_str = true;
            stripped.push('"');
            i += 1;
        } else if b == b'\'' {
            in_char = true;
            stripped.push('\'');
            i += 1;
        } else if b == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < n && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    stripped.push('\n');
                }
                i += 1;
            }
            i = (i + 2).min(n);
            stripped.push(' ');
        } else if b == b'/' && i + 1 < n && bytes[i + 1] == b'/' {
            i += 2;
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
        } else {
            stripped.push(b as char);
            i += 1;
        }
    }
    let mut out = String::with_capacity(stripped.len());
    for line in stripped.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        out.push_str(t);
        out.push('\n');
    }
    out
}

const LIB_STATS_DTOR: &str = "\
#if defined(__GNUC__) || defined(__clang__)\n\
__attribute__((destructor)) static void __cm_lib_stats_dtor(void) {\n\
    if (rt_stats_on || rt_stats_json_path[0] != 0) {\n\
        rt_stats_report(rt_stats_on);\n\
        rt_stats_on = 0;\n\
        rt_stats_json_path[0] = 0;\n\
    }\n\
}\n\
#endif\n";

fn patch_bytes_rodata(mut s: String) -> String {
    s = s.replacen(
        "static inline void rt_bytes_free(rt_bytes b) {\n    if (b.p == NULL) return;",
        "static inline void rt_bytes_free(rt_bytes b) {\n    if (b.p == NULL || cm_is_rodata_ptr(b.p)) return;\n#if defined(__GNUC__) || defined(__clang__)\n    __asm__(\"\" : \"+r\"(b.p));\n#endif",
        1,
    );
    s = s.replacen(
        "static inline void* rt_vec_grow(void* data, int64_t len, int64_t* cap, size_t esz) {\n    int64_t nc = *cap > 0 ? *cap * 2 : 4;\n    void* nd = rt_alloc((size_t)nc * esz);\n    if (len > 0) memcpy(nd, data, (size_t)len * esz);\n    if (data != NULL) rt_free_block(data);\n    *cap = nc;\n    return nd;\n}",
        "static inline void* rt_vec_grow(void* data, int64_t len, int64_t* cap, size_t esz) {\n    int64_t nc = *cap > 0 ? *cap * 2 : (len >= 2 ? len * 2 : 4);\n    void* nd = rt_alloc((size_t)nc * esz);\n    if (len > 0) memcpy(nd, data, (size_t)len * esz);\n    if (data != NULL && !cm_is_rodata_ptr(data)) rt_free_block(data);\n    *cap = nc;\n    return nd;\n}",
        1,
    );
    s
}

fn patch_full_lib_runtime(mut rt: String, ro_preamble: &str) -> String {
    let warn_pragmas = "#if defined(__GNUC__) || defined(__clang__)\n\
                        #pragma GCC diagnostic ignored \"-Wmissing-field-initializers\"\n\
                        #pragma GCC diagnostic ignored \"-Wunused-parameter\"\n\
                        #endif\n";
    let anchor = "typedef struct { uint8_t* p; int64_t n; } rt_bytes;";
    if rt.contains(anchor) {
        rt = rt.replacen(anchor, &format!("{}\n{}{}", anchor, warn_pragmas, ro_preamble), 1);
    } else {
        rt = format!("{}{}\n{}", warn_pragmas, ro_preamble, rt);
    }
    rt = rt.replacen(
        "static inline void rt_free_block(void* p) {\n    rt_blk* blk = (rt_blk*)p - 1;",
        "static inline void rt_free_block(void* p) {\n    if (p == NULL || cm_is_rodata_ptr(p)) return;\n#if defined(__GNUC__) || defined(__clang__)\n    __asm__(\"\" : \"+r\"(p));\n#endif\n    rt_blk* blk = (rt_blk*)p - 1;",
        1,
    );
    rt = patch_bytes_rodata(rt);
    rt = rt.replacen(
        "    rt_stats_report(rt_stats_on);\n",
        "    if (rt_stats_on || rt_stats_json_path[0] != 0) { rt_stats_report(rt_stats_on); rt_stats_on = 0; rt_stats_json_path[0] = 0; }\n",
        1,
    );
    rt.push_str(LIB_STATS_DTOR);
    rt
}

fn build_freestanding_runtime(
    uses_be: bool,
    uses_arena: bool,
    uses_crc: bool,
    user_all: &str,
    bytes_fast_subs: &[(&str, &str)],
    ro_preamble: &str,
) -> String {
    let mut rt = String::with_capacity(18_000);
    rt.push_str(
        "/* caiman C backend: freestanding library runtime. */\n\
         #ifndef _POSIX_C_SOURCE\n\
         #define _POSIX_C_SOURCE 200809L\n\
         #endif\n\
         #if defined(__APPLE__) && !defined(_DARWIN_C_SOURCE)\n\
         #define _DARWIN_C_SOURCE 1\n\
         #endif\n\
         #ifdef __clang__\n\
         #pragma clang diagnostic ignored \"-Wunknown-warning-option\"\n\
         #pragma clang diagnostic ignored \"-Wunused-function\"\n\
         #pragma clang diagnostic ignored \"-Wunused-but-set-global\"\n\
         #pragma clang diagnostic ignored \"-Wtautological-compare\"\n\
         #pragma clang diagnostic ignored \"-Wreturn-type\"\n\
         #define RT_OS_TAILFN __attribute__((disable_tail_calls))\n\
         #else\n\
         #define RT_OS_TAILFN\n\
         #endif\n\
         #pragma GCC diagnostic ignored \"-Wattributes\"\n\
         #if defined(__GNUC__) || defined(__clang__)\n\
         #pragma GCC diagnostic ignored \"-Wmissing-field-initializers\"\n\
         #pragma GCC diagnostic ignored \"-Wunused-parameter\"\n\
         #endif\n\
         #include <stdint.h>\n\
         #include <stddef.h>\n\
         #include <stdbool.h>\n\
         #include <stdio.h>\n\
         #include <stdlib.h>\n\
         #include <string.h>\n\
         #include <errno.h>\n\
         #include <fcntl.h>\n\
         #include <unistd.h>\n\
         #include <sys/resource.h>\n\
         #if defined(__APPLE__) && defined(__SANITIZE_ADDRESS__)\n\
         #if defined(__GNUC__) || defined(__clang__)\n\
         #define RT_SAN_HOOK_ATTR __attribute__((weak, visibility(\"default\")))\n\
         #else\n\
         #define RT_SAN_HOOK_ATTR\n\
         #endif\n\
         RT_SAN_HOOK_ATTR const char* __lsan_default_suppressions(void);\n\
         RT_SAN_HOOK_ATTR const char* __lsan_default_suppressions(void){return \"leak:^_tlv_get_addr$\\nleak:^gmtime$\\nleak:^__Balloc_D2A$\\nleak:^libSystem_atfork_child$\\n\";}\n\
         RT_SAN_HOOK_ATTR const char* __lsan_default_options(void);\n\
         RT_SAN_HOOK_ATTR const char* __lsan_default_options(void){return \"print_suppressions=0\";}\n\
         #if !defined(__apple_build_version__)\n\
         RT_SAN_HOOK_ATTR const char* __asan_default_options(void);\n\
         RT_SAN_HOOK_ATTR const char* __asan_default_options(void){return \"detect_leaks=1\";}\n\
         #endif\n\
         #endif\n\
         enum{RT_OS_E_OTHER=0,RT_OS_E_INTR=1,RT_OS_OPEN_WRITE_TRUNC=3};\n\
         static inline int rt_os_err(void){return errno==EINTR?RT_OS_E_INTR:RT_OS_E_OTHER;}\n\
         static inline int64_t rt_os_write(int fd,const void* p,size_t n){return(int64_t)write(fd,p,n);}\n\
         static inline int rt_os_open(const char* path,int mode){(void)mode;int fd=open(path,O_WRONLY|O_CREAT|O_TRUNC,0644);if(fd>=0)fcntl(fd,F_SETFD,FD_CLOEXEC);return fd;}\n\
         static inline void rt_os_close(int fd){close(fd);}\n\
         static inline void rt_os_cpu_ns(uint64_t* u,uint64_t* s){struct rusage ru;if(getrusage(RUSAGE_SELF,&ru)!=0){*u=0;*s=0;return;}*u=(uint64_t)ru.ru_utime.tv_sec*1000000000ULL+(uint64_t)ru.ru_utime.tv_usec*1000ULL;*s=(uint64_t)ru.ru_stime.tv_sec*1000000000ULL+(uint64_t)ru.ru_stime.tv_usec*1000ULL;}\n\
         typedef unsigned char rt_unit;\n\
         typedef struct rt_desc{const char* name;size_t size;void(*drop)(void*,void**);void(*share)(void*,void***,size_t*,size_t*);}rt_desc;\n\
         typedef struct rt_hdr{uint32_t count;uint32_t flags;const rt_desc* desc;}rt_hdr;\n\
         enum{RT_F_SHARED=1,RT_F_IMMORTAL=2};\n\
         typedef struct{const char* p;size_t n;rt_hdr* h;}rt_str;\n\
         typedef struct{uint8_t* p;int64_t n;}rt_bytes;\n\
         typedef struct{char* p;size_t n;size_t cap;}rt_buf;\n\
         enum{ST_READY=0,ST_DONE=7};\n\
         typedef struct rt_task{const char* name;int status;int wnext;int64_t num;int jw;}rt_task;\n",
    );

    // Emit `.rodata` arrays + `cm_is_rodata_ptr` BEFORE `rt_pool.h` / `rt_alloc` / `rt_bytes.h`.
    rt.push_str(ro_preamble);

    // `rt_pool.h` and `rt_stats.h` (stripped and compacted).
    rt.push_str(&compact_c_source(&strip_profile_branches(RAW_RT_POOL)));
    rt.push_str(&compact_c_source(&strip_profile_branches(RAW_RT_STATS)));

    // Compact synchronous allocator, task/channel compat globals (for `gen_export_wrappers`), and exit helpers.
    rt.push_str(
        "static inline void rt_free_block(void* p){\n\
         if(p==NULL||cm_is_rodata_ptr(p))return;\n\
         #if defined(__GNUC__) || defined(__clang__)\n\
         __asm__(\"\" : \"+r\"(p));\n\
         #endif\n\
         rt_blk* blk=(rt_blk*)p-1;rt_unlink_blk(blk);rt_stat_free(blk->size);rt_blk_release(blk);}\n\
         static inline void* rt_alloc(size_t n){rt_blk* b=rt_blk_get(n,1);if(b==NULL){fprintf(stderr,\"error: out of memory\\n\");exit(1);}rt_stat_alloc(n,0,1,RT_SITE_BLOCK);rt_link_blk(b);return(void*)(b+1);}\n\
         static inline void* rt_calloc_zeroed(size_t count,size_t elem_size){if(elem_size!=0&&count>(SIZE_MAX-sizeof(rt_blk))/elem_size){fprintf(stderr,\"error: out of memory\\n\");exit(1);}size_t n=count*elem_size;rt_blk* b=rt_blk_get(n,1);if(b==NULL){fprintf(stderr,\"error: out of memory\\n\");exit(1);}rt_stat_alloc(n,0,1,RT_SITE_BLOCK);rt_link_blk(b);return(void*)(b+1);}\n",
    );
    if uses_arena {
        rt.push_str("#ifdef RT_ARENA_GUARD\nstatic inline void rt_quar_drain(void);\n#endif\n");
    }
    rt.push_str("static inline void rt_release_all(void){int k;\n");
    if uses_arena {
        rt.push_str("#ifdef RT_ARENA_GUARD\nrt_quar_drain();\n#endif\n");
    }
    rt.push_str(
        "while(rt_blocks!=NULL){rt_blk* n=rt_blocks->next;free(rt_blocks);rt_blocks=n;}\n\
         for(k=RT_POOL_MIN_LOG;k<=RT_POOL_MAX_LOG;k++){while(rt_pool[k]!=NULL){rt_blk* n=rt_pool[k]->anext;free(rt_pool[k]);rt_pool[k]=n;}rt_pool_n[k]=0;}}\n\
         static rt_task** rt_tasks=NULL;static int* rt_tfree=NULL;static int rt_ntasks=0;static int rt_tfh=-1;static int rt_tft=-1;static int64_t rt_nspawned=0;static int rt_cur=0;\n\
         static void* rt_chans=NULL;static int rt_nchans=0;static int* rt_cfree=NULL;static int rt_cfh=-1;static int rt_cft=-1;static int64_t rt_nchanmade=0;static void* rt_dead_tab=NULL;\n\
         static uint64_t rt_step=0;static int rt_trace_mode=3;static int64_t rt_serial_ctr=0;\n\
         static inline int rt_add_task(rt_task* t){if(rt_ntasks==rt_captasks){int nc=rt_captasks?rt_captasks*2:4;rt_task** np=(rt_task**)rt_alloc(sizeof(rt_task*)*(size_t)nc);rt_task** old=rt_tasks;if(rt_ntasks>0)memcpy(np,rt_tasks,sizeof(rt_task*)*(size_t)rt_ntasks);rt_tasks=np;rt_captasks=nc;if(old!=NULL)rt_free_block(old);}rt_tasks[rt_ntasks]=t;return rt_ntasks++;}\n\
         static inline void rt_chan_tables_release(void){(void)rt_tfree;(void)rt_tfh;(void)rt_tft;(void)rt_nspawned;(void)rt_chans;(void)rt_nchans;(void)rt_cfree;(void)rt_cfh;(void)rt_cft;(void)rt_nchanmade;(void)rt_dead_tab;(void)rt_serial_ctr;(void)rt_step;\n\
         #ifdef RT_ARENA_GUARD\n\
         (void)rt_arena_dead_obj;\n\
         #endif\n\
         }\n\
         static inline void rt_free_frames(void){}\n",
    );

    // Optional glue sections seeded by `user_all` + core runtime calls.
    let need_trace = user_all.contains("rt_trace_text")
        || user_all.contains("rt_eprint_text")
        || user_all.contains("rt_raw_line")
        || user_all.contains("rt_printing")
        || user_all.contains("rt_tracing")
        || user_all.contains("rt_untraced");
    let need_stack_chk = user_all.contains("RT_STACK_CHECK");
    let need_arg = user_all.contains("rt_arg(");
    let need_parse_int = user_all.contains("rt_parse_int(");
    let need_int_str = user_all.contains("rt_int_str(");
    let need_host_exit = user_all.contains("rt_host_exit(");
    let need_hdr = need_int_str
        || user_all.contains("rt_str_new")
        || user_all.contains("rt_str_release")
        || user_all.contains("rt_str_retain")
        || user_all.contains("rt_str_pin")
        || user_all.contains("rt_str_cat")
        || user_all.contains("rt_str_from_bytes")
        || user_all.contains("rt_path_from_bytes")
        || user_all.contains("rt_retain")
        || user_all.contains("rt_dec_slow")
        || user_all.contains("rt_rc_overflow");

    let mut glue = String::new();
    glue.push_str(
        "static inline void rt_exit(int code){fflush(stdout);if(rt_stats_on||rt_stats_json_path[0]!=0){rt_stats_report(rt_stats_on);rt_stats_on=0;rt_stats_json_path[0]=0;}rt_buf_free(&rt_sb);rt_release_all();exit(code);}\n\
         static inline void rt_fail_b(rt_buf* msg){const char* who=(rt_tasks!=NULL&&rt_ntasks>0&&rt_tasks[rt_cur]!=NULL)?rt_tasks[rt_cur]->name:\"export\";fprintf(stderr,\"error: runtime error in `%s`: %.*s\\n\",who,(int)msg->n,msg->p==NULL?\"\":msg->p);rt_buf_free(msg);rt_exit(1);}\n\
         static inline void rt_fail_s(const char* s){rt_buf m;memset(&m,0,sizeof m);rt_b_str(&m,s);rt_fail_b(&m);}\n",
    );
    if user_all.contains("rt_f_to_int") {
        glue.push_str("static inline int64_t rt_f_to_int(double x){if(!(x>=-9223372036854775808.0&&x<9223372036854775808.0))rt_fail_s(\"float out of range for Int\");return(int64_t)x;}\n");
    }
    if need_trace {
        glue.push_str(
            "static inline int rt_tracing(void){return rt_trace_mode==1||rt_trace_mode==2;}\n\
             static inline int rt_printing(void){return rt_trace_mode!=0;}\n\
             static inline void rt_untraced(void){rt_step++;}\n\
             static inline void rt_raw_line(rt_bytes s){if(s.n>0)fwrite(s.p,1,(size_t)s.n,stdout);putchar('\\n');}\n\
             static inline void rt_eprint_text(void){rt_b_str(&rt_sb,\"\\n\");fwrite(rt_sb.p,1,rt_sb.n,stderr);}\n\
             static inline void rt_trace_text(const char* verb){rt_step++;if(rt_trace_mode==3&&verb[0]=='p'){if(rt_sb.n>0)fwrite(rt_sb.p,1,rt_sb.n,stdout);putc('\\n',stdout);return;}if(!rt_tracing())return;FILE* sink=rt_trace_mode==2?stderr:stdout;fprintf(sink,\"step %llu: riverflow 0 %s: \",(unsigned long long)rt_step,verb);if(rt_sb.n>0)fwrite(rt_sb.p,1,rt_sb.n,sink);putc('\\n',sink);}\n",
        );
    }
    if need_stack_chk {
        glue.push_str(
            "static char* rt_stack_limit=NULL;\n\
             __attribute__((noinline,cold,noreturn,unused)) static void rt_deep(const char* fn){rt_buf m;memset(&m,0,sizeof m);rt_b_str(&m,\"recursion too deep in `\");rt_b_str(&m,fn);rt_b_str(&m,\"` (stack exhausted; CAIMAN_STACK_MB raises it)\");rt_fail_b(&m);rt_exit(1);for(;;){}}\n\
             #define RT_STACK_CHECK(fn) do{if(__builtin_expect((char*)__builtin_frame_address(0)<rt_stack_limit,0))rt_deep(fn);}while(0)\n",
        );
    }
    if need_arg {
        glue.push_str(
            "static int rt_argc=0;static char** rt_argv=NULL;\n\
             static inline rt_str rt_arg(int64_t i){rt_str s={\"\",0,NULL};if(i>=0&&i+1<(int64_t)rt_argc){s.p=rt_argv[i+1];s.n=strlen(rt_argv[i+1]);}return s;}\n",
        );
    }
    if need_parse_int {
        glue.push_str(
            "static inline int rt_parse_int(rt_str s,int64_t* out){size_t i=0,j;int neg=0,over=0;uint64_t acc=0,limit;if(s.n==0)return 3;if(s.p[0]=='-'||s.p[0]=='+'){neg=s.p[0]=='-';i=1;}if(i==s.n)return 2;for(j=i;j<s.n;j++)if(s.p[j]<'0'||s.p[j]>'9')return 2;limit=neg?UINT64_C(9223372036854775808):UINT64_C(9223372036854775807);for(j=i;j<s.n;j++){if(!over){if(__builtin_mul_overflow(acc,(uint64_t)10,&acc)||__builtin_add_overflow(acc,(uint64_t)(s.p[j]-'0'),&acc)||acc>limit)over=1;}}if(over)return 1;*out=neg?(int64_t)((uint64_t)0-acc):(int64_t)acc;return 0;}\n",
        );
    }
    if need_int_str {
        glue.push_str(
            "static inline rt_str rt_int_str(int64_t n){char buf[24];int len=snprintf(buf,sizeof buf,\"%lld\",(long long)n);char* p;rt_str r=rt_str_new((size_t)len,&p);memcpy(p,buf,(size_t)len);return r;}\n",
        );
    }
    if need_host_exit {
        glue.push_str("static inline void rt_host_exit(int64_t code){rt_step++;rt_exit((int)code);}\n");
    }
    glue.push_str(
        "static inline void rt_init_process(void){const char* tm=getenv(\"CAIMAN_TRACE\");const char* st=getenv(\"CAIMAN_STATS\");const char* sj=getenv(\"CAIMAN_STATS_JSON\");size_t k=sj!=NULL?strlen(sj):0;setvbuf(stdout,NULL,_IOLBF,0);if(tm!=NULL&&strcmp(tm,\"off\")==0)rt_trace_mode=0;if(tm!=NULL&&strcmp(tm,\"stderr\")==0)rt_trace_mode=2;if(tm!=NULL&&(strcmp(tm,\"on\")==0||strcmp(tm,\"stdout\")==0))rt_trace_mode=1;if(st!=NULL&&strcmp(st,\"1\")==0)rt_stats_on=1;if(k>0&&k<sizeof rt_stats_json_path)memcpy(rt_stats_json_path,sj,k+1);(void)rt_trace_mode;}\n",
    );
    glue.push_str(LIB_STATS_DTOR);

    // Prune `rt_text.h` and `rt_bytes.h` BEFORE applying `BYTES_FAST_SUBS` so `// core: id=` boundaries are exact.
    let text_raw = strip_profile_branches_opt(RAW_RT_TEXT, true);
    let bytes_raw = strip_profile_branches_opt(RAW_RT_BYTES, true);

    let mut seeds = HashSet::new();
    collect_idents_into(user_all, &mut seeds);
    collect_idents_into(&glue, &mut seeds);
    if user_all.contains("RT_VC(") {
        seeds.insert("rt_vec_oob".to_string());
    }
    if uses_be {
        // Ensure `BYTES_FAST_SUBS` anchors (`rt_bytes_oob` on `rt_bytes_chk` and `RT_BYTES_FAST_BE` on `rt_bytes_be_get`) exist.
        seeds.insert("rt_bytes_chk".to_string());
        seeds.insert("rt_bytes_be_get".to_string());
    }
    if uses_arena {
        collect_idents_into(&strip_profile_branches(RAW_RT_ARENA), &mut seeds);
    }
    if uses_crc {
        collect_idents_into(&strip_profile_branches(RAW_RT_CRC), &mut seeds);
    }
    let mut filtered = filter_core_headers_uncompacted(vec![split_core_items(&text_raw), split_core_items(&bytes_raw)], &seeds);
    let text_c = compact_c_source(&filtered.remove(0));
    let mut bytes_c = filtered.remove(0);
    if uses_be {
        for (from, to) in bytes_fast_subs {
            bytes_c = bytes_c.replacen(from, to, 1);
        }
    }
    bytes_c = patch_bytes_rodata(bytes_c);
    bytes_c = bytes_c.replacen(
        "__attribute__((noinline, cold, noreturn)) static void rt_bytes_arena_fail(void)",
        "__attribute__((noinline, cold, noreturn, unused)) static void rt_bytes_arena_fail(void)",
        1,
    );
    let bytes_c = compact_c_source(&bytes_c);

    if need_hdr {
        rt.push_str(&compact_c_source(&strip_profile_branches(RAW_RT_HDR)));
    }
    rt.push_str(&text_c);
    rt.push_str(&glue);
    rt.push_str(&bytes_c);

    if uses_arena {
        rt.push_str(&compact_c_source(&strip_profile_branches(RAW_RT_ARENA)));
    }
    if uses_crc {
        rt.push_str(&compact_c_source(&strip_profile_branches(RAW_RT_CRC)));
    }
    rt
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fmt_f64_c11_preserves_specials_and_negative_zero() {
        assert_eq!(fmt_f64_c11(0.0_f64.to_bits()), "0.0");
        assert_eq!(fmt_f64_c11((-0.0_f64).to_bits()), "-0.0");
        assert_eq!(fmt_f64_c11(f64::NAN.to_bits()), "__builtin_nan(\"\")");
        assert_eq!(fmt_f64_c11(f64::INFINITY.to_bits()), "__builtin_huge_val()");
        assert_eq!(fmt_f64_c11(f64::NEG_INFINITY.to_bits()), "(-__builtin_huge_val())");
        assert_eq!(fmt_f64_c11(0.5_f64.to_bits()), "0.5");
        assert_eq!(fmt_f64_c11((-1.25_f64).to_bits()), "-1.25");
        // Subnormal min positive
        let sub = f64::from_bits(1);
        let s = fmt_f64_c11(sub.to_bits());
        assert!(s == "5e-324" || s == "0x0.0000000000001p-1022", "{s}");
        // Negative zero is NOT all-zero
        let neg_zero_tbl = TableData::F64(vec![0.0_f64.to_bits(), (-0.0_f64).to_bits()]);
        assert!(!neg_zero_tbl.is_all_zero());
        let decl = neg_zero_tbl.emit_c_decl("__cm_ro_f64_0", &mut false);
        assert!(decl.contains("{0.0,-0.0}"), "{decl}");
    }

    #[test]
    fn fmt_i64_c11_handles_min_and_packed_weights() {
        let mut used_p4 = false;
        assert_eq!(fmt_i64_c11(i64::MIN, &mut used_p4), "(-9223372036854775807LL - 1)");
        assert_eq!(fmt_i64_c11(0, &mut used_p4), "0");
        assert_eq!(fmt_i64_c11(-42, &mut used_p4), "-42");
        assert!(!used_p4);
        // Packed 4xi16 weights pick compact `P(a,b,c,d)`
        let packed = (12u16 as u64) | ((2u16 as u64) << 16) | ((1u16 as u64) << 32) | (((-11i16) as u16 as u64) << 48);
        assert_eq!(fmt_i64_c11(packed as i64, &mut used_p4), "P(12,2,1,-11)");
        assert!(used_p4);
    }

    #[test]
    fn compact_c_source_preserves_strings_and_macros() {
        let src = r#"
/* block comment */
#define FOO(x) do { \
    const char* s = "/* keep // this */"; \
} while (0) // trailing
int x = 1; /* mid */
"#;
        let c = compact_c_source(src);
        assert!(c.contains("\"/* keep // this */\""), "{c}");
        assert!(!c.contains("block comment"), "{c}");
        assert!(!c.contains("trailing"), "{c}");
        assert!(!c.contains("mid"), "{c}");
        assert!(c.contains("int x = 1;"), "{c}");
    }

    #[test]
    fn bytes_rodata_decl_includes_64_byte_asan_guard_prefix() {
        let tbl = TableData::Bytes(vec![0xde, 0xad, 0xbe, 0xef]);
        let decl = tbl.emit_c_decl("__cm_ro_u8_0", &mut false);
        assert!(decl.contains("static const uint8_t __cm_ro_u8_0[64 + 4] CM_RO_BYTES_KEEP = {[64]=222,173,190,239};"), "{decl}");
    }

    #[test]
    fn prune_export_reachable_drops_unused_structs_enums_statics_and_unwinds() {
        let src = r#"
enum DeadErr { Bad }
impl Error for DeadErr { code: "D", retryable: false, personal: false }
resource type DeadRes closes DeadErr {
    id: Int,
    on_unwind(self) { discard self.close(); }
}
struct DeadStruct { x: Int }
static DEAD_CONST: Int = 99;
static LIVE_CONST: Int = 7;
fn dead_helper(): Int { DEAD_CONST }
fn live_helper(a: Int): Int { a + LIVE_CONST }

@export(symbol: "cm_live")
pub fn live(a: Int): Int { live_helper(a) }

pub fn main() { print(dead_helper()); }
"#;
        let prog = crate::parser::parse(src).expect("parse");
        let pruned = prune_export_reachable(&prog).expect("should prune");
        let fn_names: Vec<&str> = pruned.fns.iter().map(|f| f.name.as_str()).collect();
        assert!(fn_names.contains(&"live") && fn_names.contains(&"live_helper"), "{fn_names:?}");
        assert!(!fn_names.contains(&"main") && !fn_names.contains(&"dead_helper"), "{fn_names:?}");
        assert!(!fn_names.iter().any(|n| n.contains("unwind")), "unused resource unwind leaked: {fn_names:?}");
        assert!(pruned.structs.is_empty(), "{:?}", pruned.structs);
        assert!(pruned.enums.is_empty(), "{:?}", pruned.enums);
        assert_eq!(pruned.statics.len(), 1);
        assert_eq!(pruned.statics[0].name, "LIVE_CONST");
    }

    #[test]
    fn prepare_lib_dedups_tables_separates_ro_and_mut_and_folds_hex_helper() {
        let src = r#"
fn hex_nib(c: Int): Int {
    if c >= 48 && c <= 57 { c - 48 }
    else if c >= 97 && c <= 102 { c - 87 }
    else { 0 }
}
fn bytes_from_hex(s: borrow Str): Bytes {
    let raw = bytes_from_str(s);
    let n = bytes_len(raw) / 2;
    var out = bytes_with_cap(n);
    var i = 0;
    while i < n {
        let hi = hex_nib(widen(bytes_get(raw, i * 2)));
        let lo = hex_nib(widen(bytes_get(raw, i * 2 + 1)));
        bytes_push_be(out, 1, (hi << 4) | lo);
        i = i + 1;
    }
    out
}
fn w_a(): Vec[Float] { [1.5, -0.0, float_from_bits(0x3ff0000000000000)] }
fn w_b(): Vec[Float] { [1.5, -0.0, 1.0] }

@export(symbol: "cm_ro_f")
pub fn ro_f(i: Int): Float {
    let a = w_a();
    let b = w_b();
    a[i] + b[i]
}

@export(symbol: "cm_mut_f")
pub fn mut_f(i: Int): Float {
    var a = w_a();
    a[0] = 9.0;
    a[i]
}

@export(symbol: "cm_hex_byte")
pub fn hex_byte(i: Int): Int {
    let b = bytes_from_hex("deadbeef01020304ff");
    widen(bytes_get(b, i))
}
"#;
        let prog = crate::parser::parse(src).expect("parse");
        let (prepared, plan) = prepare_lib(&prog);
        let prepared = prepared.expect("prepared");
        let fn_names: Vec<&str> = prepared.fns.iter().map(|f| f.name.as_str()).collect();
        // `w_a`, `w_b`, `bytes_from_hex`, and `hex_nib` must all be dead-code eliminated!
        for dead in ["w_a", "w_b", "bytes_from_hex", "hex_nib"] {
            assert!(!fn_names.contains(&dead), "expected `{dead}` to be pruned: {fn_names:?}");
        }
        // Only 2 deduplicated tables: 1 Vec[Float] table (shared by w_a & w_b) + 1 Bytes table (hex blob).
        assert_eq!(plan.tables.len(), 2, "tables: {:?}", plan.tables);
        let preamble = emit_plan_preamble(&plan);
        assert!(preamble.contains("static const double __cm_ro_f64_0[3] CM_RO_KEEP = {1.5,-0.0,1.0};"), "{preamble}");
        assert!(preamble.contains("static const uint8_t __cm_ro_u8_1[64 + 9] CM_RO_BYTES_KEEP = {[64]=222,173,190,239,1,2,3,4,255};"), "{preamble}");
    }
}
