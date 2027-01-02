//! Parser for the prototype subset. Produces the AST used by the checker and interpreter.

use crate::lexer::{lex_at, Tok, Token};
use std::collections::HashSet;
use std::cell::RefCell;
use std::rc::Rc;

/// The fix for a result that would be a tuple (R-TYP-4, DECISIONS 116.162): two or more results travel as one named struct.
pub const STRUCT_FORM_FIX: &str = "return a struct: declare `struct S { a: T, b: U }`, return `S { a: x, b: y }`, bind `let S { a, b } = f();`";

/// The conversion a `?` applies to its error (R-RES-3): the name of the `convert` function to
/// call, set by the type checker (`types.rs`) and read by the interpreter. The parser leaves it empty.
pub type ConvSite = RefCell<Option<String>>;

/// The integer type of a literal, an arithmetic or comparison operation, or a negation, as the type checker
/// resolved it (R-RES-5, DECISIONS.md 22.2). The parser leaves every site `Int`; the checker sets it, and the
/// interpreter and the C backend read it. Shared (`Rc`) because the checker sets it after the tree is built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IntTy {
    Int,
    Int8,
    Int16,
    Int32,
    Int64,
    UInt8,
    UInt16,
    UInt32,
    UInt64,
    /// Not an integer: the site of an operation on `Float` (64-bit IEEE, no overflow check). Last, because
    /// `mir_hir` indexes its type table by the order of this enum.
    Float,
}

impl IntTy {
    /// The width in bits (`Int` is 64, DECISIONS.md 33.1).
    pub fn bits(self) -> u32 {
        match self {
            IntTy::Float | IntTy::Int | IntTy::Int64 | IntTy::UInt64 => 64,
            IntTy::Int32 | IntTy::UInt32 => 32,
            IntTy::Int16 | IntTy::UInt16 => 16,
            IntTy::Int8 | IntTy::UInt8 => 8,
        }
    }

    /// Whether the type has negative values.
    pub fn signed(self) -> bool {
        matches!(self, IntTy::Float | IntTy::Int | IntTy::Int8 | IntTy::Int16 | IntTy::Int32 | IntTy::Int64)
    }

    /// The inclusive range of values of the type.
    pub fn range(self) -> (i128, i128) {
        match self {
            IntTy::Float => (i64::MIN as i128, i64::MAX as i128),
            IntTy::Int | IntTy::Int64 => (i64::MIN as i128, i64::MAX as i128),
            IntTy::Int8 => (i8::MIN as i128, i8::MAX as i128),
            IntTy::Int16 => (i16::MIN as i128, i16::MAX as i128),
            IntTy::Int32 => (i32::MIN as i128, i32::MAX as i128),
            IntTy::UInt8 => (0, u8::MAX as i128),
            IntTy::UInt16 => (0, u16::MAX as i128),
            IntTy::UInt32 => (0, u32::MAX as i128),
            IntTy::UInt64 => (0, u64::MAX as i128),
        }
    }
}

/// A site whose integer type the checker sets (see `IntTy`).
pub type IntSite = Rc<RefCell<IntTy>>;

/// A new site, typed `Int` until the checker sets it.
pub fn int_site() -> IntSite {
    Rc::new(RefCell::new(IntTy::Int))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    pub fns: Vec<FnDef>,
    /// `impl Error for X { ... }` items (R-RES-1).
    pub impls: Vec<ErrorImpl>,
    /// `impl Convert[A, B] for A { fn convert(self): B { ... } }` items (R-RES-3).
    pub converts: Vec<ConvertImpl>,
    /// `trait Name { fn m(self): T; ... }` declarations (R-TRT-1). Their methods are signatures only.
    pub traits: Vec<TraitDef>,
    /// `impl Trait for Type { ... }` items of a user trait (R-TRT-1). Their methods are in `fns`.
    pub trait_impls: Vec<TraitImpl>,
    /// `struct`, `unique type` and `resource type` declarations (R-OWN-7, R-OWN-10, R-SND-3, R-OWN-8).
    pub structs: Vec<StructDef>,
    /// `enum` declarations: variants with payload fields (R-SND-3, R-OWN-8).
    pub enums: Vec<EnumDef>,
    /// `static NAME: T = literal;` items (R-SND-7).
    pub statics: Vec<StaticDef>,
    /// `test "name" { ... }` items (R-TST-1). Parsed always; only `caiman test` (testrun.rs) looks at them.
    pub tests: Vec<TestDef>,
    /// `examples f { cells => want; }` items (R-TST-3). Same rule as `tests`.
    pub examples: Vec<ExamplesDef>,
    /// `bench f { cells [=> want]; }` items (lane 049, BENCH_DESIGN 2.1): the `examples` row grammar with an optional want. Same rule as `tests`.
    pub benches: Vec<ExamplesDef>,
    /// `registry NAME: Registry[K, fn(P): R with E] { k => f, ... };` items (lane 035 S6, R-TRT-11).
    pub registries: Vec<RegistryDef>,
    /// Lane 192 (A5): first virtual line of a file other than the entry file; 0 = the entry file alone.
    pub imported_from: usize,
}

/// `registry NAME: Registry[Int, fn(P..): R with E..] { k => f, ... };` (lane 035 S6, R-TRT-11): a const table from an
/// integer key to a named function. `mono.rs` lowers it to the function `NAME$call` (a match on the key with a direct
/// call per entry, `None` otherwise), so the backends see no function value. The function type is written only here.
#[derive(Debug, Clone, PartialEq)]
pub struct RegistryDef {
    pub name: String,
    /// The file is `// modes: new`: an unmarked parameter type of `F` is read when unique-kind (D1, D3).
    pub read_default: bool,
    /// The key type `K` as written (must be `Int`, E0612).
    pub key: Type,
    /// The parameter types of `F`, modes included (`borrow Req`).
    pub params: Vec<Type>,
    /// The result type of `F`.
    pub ret: Type,
    /// The effects of `F` (empty for a pure function type).
    pub effects: Vec<String>,
    /// Each entry: its key literal, the name of its function, and its line.
    pub entries: Vec<(Lit, String, usize)>,
    pub line: usize,
}

/// `test "name" { ... }`. A `check e;` statement inside is the call `check#(e)` until testrun.rs lowers it.
#[derive(Debug, Clone, PartialEq)]
pub struct TestDef {
    pub name: String,
    pub body: Block,
    pub line: usize,
}

/// `examples f { ... }`: one unit per row (R-TST-3).
#[derive(Debug, Clone, PartialEq)]
pub struct ExamplesDef {
    pub func: String,
    pub rows: Vec<ExRow>,
    pub line: usize,
}

/// One row: the argument cells and what the call must do.
#[derive(Debug, Clone, PartialEq)]
pub struct ExRow {
    pub cells: Vec<Expr>,
    pub want: Want,
    pub line: usize,
    /// The `each` cells of the row, by cell position (lane 131); the cell itself is the variable. Empty for a plain row.
    pub each: Vec<(usize, EachCell)>,
}

/// `each x in LO..HI [where f]` or `each x in [v1, v2, ...] [where f]`: a row cell that the runner expands into one
/// concrete row per value (lane 131, DECISIONS 116.131). `each`, `in` and `where` are read by position inside an
/// `examples` row only; they are no words anywhere else.
#[derive(Debug, Clone, PartialEq)]
pub struct EachCell {
    pub var: String,
    pub set: EachSet,
    /// `where f`: a named pure `fn f(x): Bool` that selects the values the row runs on (DECISIONS 103.40).
    pub guard: Option<String>,
    pub line: usize,
}

/// The values of an `each` cell: a half-open integer range (as `for`), or a list of Int, Bool or payload-free enum values.
#[derive(Debug, Clone, PartialEq)]
pub enum EachSet {
    Range(i64, i64),
    List(Vec<Expr>),
}

/// The right side of an example row: a value (`==`), `is Pattern`, or `panics ["text"]`.
#[derive(Debug, Clone, PartialEq)]
pub enum Want {
    Value(Expr),
    Is(Pat),
    Panics(Option<String>),
    /// A `bench` row without `=> want`: the row is timed, not checked.
    Nothing,
}

/// `static NAME: T = literal;` (R-SND-7). `mutable` is set by `static mut`, which is E0407.
#[derive(Debug, Clone, PartialEq)]
pub struct StaticDef {
    pub name: String,
    pub mutable: bool,
    pub ty: Type,
    pub value: Lit,
    pub line: usize,
}

/// `impl Convert[From, To] for From { fn convert(self): To { ... } }` (R-RES-3). The method is
/// stored in `Program::fns` under the name `convert[From,To]`; `has_method` is false when it is missing.
#[derive(Debug, Clone, PartialEq)]
pub struct ConvertImpl {
    pub from: String,
    pub to: String,
    pub line: usize,
    pub has_method: bool,
}

/// `trait Name { fn m(self): T; ... }` (R-TRT-1). `methods` are signatures: their bodies are empty and their
/// receiver is the first parameter, typed `Self` (or `borrow Self` / `unique Self`).
#[derive(Debug, Clone, PartialEq)]
pub struct TraitDef {
    pub send: bool,
    pub tparams: Vec<TypeParam>,
    pub name: String,
    pub methods: Vec<FnDef>,
    pub line: usize,
    /// `sealed trait`: its implementors are the closed set of this package (lane 035 S3, R-TRT-9, R-TRT-10).
    pub sealed: bool,
}

/// `impl Trait for Type { fn m(self): T { ... } }` (R-TRT-1). Each method is stored in `Program::fns` under the
/// name `Trait::m[Type]`; `methods` lists the method names as written.
#[derive(Debug, Clone, PartialEq)]
pub struct TraitImpl {
    pub trait_args: Vec<Type>,
    pub for_ty: Type,
    pub tparams: Vec<TypeParam>,
    pub trait_name: String,
    pub type_name: String,
    pub line: usize,
    pub methods: Vec<String>,
}

/// One type parameter of a generic function and its trait bounds (`T: Ord + Show`), lane 035 S1.
#[derive(Debug, Clone, PartialEq)]
pub struct TypeParam {
    pub name: String,
    pub bounds: Vec<String>,
}

/// The type arguments of a call of a generic function, in parameter order (lane 035 S1). The checker sets them
/// (`None` until then, and for every call of a function that is not generic); `mono.rs` reads them.
pub type InstSite = Rc<RefCell<Option<Vec<Type>>>>;

/// The `source` the parser puts on each type argument a call writes (`f[Int](x)`, lane 459): the checker reads a site as the types
/// written only when every type carries it, and keeps it on the types it resolves for such a call, so a second check pass over the
/// same tree (the checks run twice before `mono.rs`) reads an inferred call as inferred and an explicit one as explicit.
pub const EXPLICIT_TYPE_ARG: &str = "#explicit";

/// Marks `t` as an explicit type argument while preserving any `with:...` effect list stored in `t.source`.
pub fn mark_explicit_type_arg(t: &mut Type) {
    match &t.source {
        Some(s) if s == EXPLICIT_TYPE_ARG || s.starts_with("#explicit|") => {}
        Some(s) => t.source = Some(format!("{}|{}", EXPLICIT_TYPE_ARG, s)),
        None => t.source = Some(EXPLICIT_TYPE_ARG.to_string()),
    }
}

/// Whether `t` carries the `#explicit` type-argument marker.
pub fn is_explicit_type_arg(t: &Type) -> bool {
    t.source.as_deref().is_some_and(|s| s == EXPLICIT_TYPE_ARG || s.starts_with("#explicit|"))
}

/// Strips `#explicit|` and `#idempotent|` markers from `Type.source`, returning the underlying tag.
pub fn strip_explicit_marker(source: Option<&str>) -> Option<String> {
    match source {
        Some(s) if s == EXPLICIT_TYPE_ARG => None,
        Some(s) => s.strip_prefix("#explicit|").map(str::to_string).or_else(|| Some(s.to_string())),
        None => None,
    }
}

/// Whether a `fn(...)` AST `Type` carries the `idempotent` modifier.
pub fn fn_type_is_idempotent(t: &Type) -> bool {
    let raw = strip_explicit_marker(t.source.as_deref());
    raw.as_deref().is_some_and(|s| s == "#idempotent" || s.starts_with("#idempotent|"))
}

/// Extracts the `with` effect names stored on a `fn(...)` AST `Type`.
pub fn fn_type_effects(t: &Type) -> Vec<String> {
    let raw = strip_explicit_marker(t.source.as_deref());
    let after_idemp = match raw.as_deref() {
        Some("#idempotent") => None,
        Some(s) => s.strip_prefix("#idempotent|").or(Some(s)),
        None => None,
    };
    match after_idemp.and_then(|s| s.strip_prefix("with:")) {
        Some("") | None => Vec::new(),
        Some(rest) => rest.split(',').filter(|x| !x.is_empty()).map(str::to_string).collect(),
    }
}

/// A new, unresolved `InstSite`.
pub fn inst_site() -> InstSite {
    Rc::new(RefCell::new(None))
}

/// The function a method call resolves to (`Trait::m[Type]`). The checker sets it (R-TRT-1) and `mono.rs` reads it
/// to rewrite the call; it is `None` until the checker has resolved the call.
pub type TraitSite = Rc<RefCell<Option<String>>>;

/// A new, unresolved `TraitSite`.
pub fn trait_site() -> TraitSite {
    Rc::new(RefCell::new(None))
}

/// `struct Name { field: Type, ... }` (counted, R-OWN-10), `unique type Name { ... }` (unique) or
/// `resource type Name closes E { ... }` (a linear OS resource, R-OWN-7; `on_unwind` is required, R-OWN-9).
#[derive(Debug, Clone, PartialEq)]
pub struct StructDef {
    pub tparams: Vec<TypeParam>,
    pub name: String,
    /// `unique` or `resource`: the values of this type are unique (R-OWN-10).
    pub unique: bool,
    pub resource: bool,
    /// The close error type of a resource type (R-OWN-7).
    pub closes: Option<String>,
    pub fields: Vec<(String, Type)>,
    pub line: usize,
    /// The `on_unwind(self)` clause of a resource type; its body is `Program::fns[fn_name]`.
    pub unwind: Option<Unwind>,
    /// The attributes written before the declaration (lane 315): `@foreign(lib:, reason:, closes:)` on a `resource type` makes
    /// it a foreign handle, `@repr(c)` on a `struct` gives it the C layout of its scalar fields.
    pub attrs: Vec<Attr>,
    /// The parser wrote `unwind` (the `on_unwind` of a foreign handle, `discard self.close();`), not the program (lane 315 D1).
    pub synth_unwind: bool,
}

impl StructDef {
    /// The attribute `name`, if written.
    pub fn attr(&self, name: &str) -> Option<&Attr> {
        self.attrs.iter().find(|a| a.name == name)
    }
    /// A foreign handle (lane 315 D1): a `resource type` carrying `@foreign`. Its hidden C pointer is not a Caiman field, so
    /// `fields` is empty; the C backend adds the pointer, and its `close()` calls `foreign_closer`.
    pub fn is_handle(&self) -> bool {
        self.resource && self.attr("foreign").is_some()
    }
    /// `closes: c_name` of a foreign handle: the C function that frees the hidden pointer.
    pub fn foreign_closer(&self) -> Option<&str> {
        let a = self.attr("foreign")?.args.iter().find(|a| a.key.as_deref() == Some("closes"))?;
        match &a.value {
            AttrVal::Path(p) if p.len() == 1 => Some(p[0].as_str()),
            _ => None,
        }
    }
    /// `lib: X` of the `@foreign` of a foreign handle, when it is one name (read by the C backend and the audit listing).
    #[allow(dead_code)]
    pub fn foreign_lib(&self) -> Option<&str> {
        let a = self.attr("foreign")?.args.iter().find(|a| a.key.as_deref() == Some("lib"))?;
        match &a.value {
            AttrVal::Path(p) if p.len() == 1 => Some(p[0].as_str()),
            _ => None,
        }
    }
    /// `@repr(c)` is written on a counted `struct`.
    pub fn is_repr_c(&self) -> bool {
        !self.unique && !self.resource && self.attr("repr").is_some_and(|a| a.args.first().is_some_and(|x| x.key.is_none() && matches!(&x.value, AttrVal::Path(p) if p.len() == 1 && p[0] == "c")))
    }
    /// `ctype: "name"` of `@repr(c, ctype: "name")`: the library's own C type, used instead of a generated typedef.
    pub fn repr_ctype(&self) -> Option<&str> {
        let a = self.attr("repr")?.args.iter().find(|a| a.key.as_deref() == Some("ctype"))?;
        match &a.value {
            AttrVal::Lit(Lit::Str(s)) => Some(s.as_str()),
            _ => None,
        }
    }
}

/// `on_unwind(self) [deadline N] { ... }` (R-OWN-9). The deadline counts logical steps: a stand-in for the
/// duration literal of the calculus (DECISIONS.md 17.5, RULE_FINDINGS.md finding 34).
#[derive(Debug, Clone, PartialEq)]
pub struct Unwind {
    pub fn_name: String,
    pub deadline: Option<i64>,
    pub line: usize,
}

/// `enum Name { V(T, U), W }`.
#[derive(Debug, Clone, PartialEq)]
pub struct EnumDef {
    /// Lowered open trait whose coercions are all call-scoped borrows.
    pub borrowed_port: bool,
    pub tparams: Vec<TypeParam>,
    pub name: String,
    pub unique: bool,
    pub variants: Vec<(String, Vec<Type>)>,
    pub line: usize,
}

/// A literal in an `impl` body.
#[derive(Debug, Clone, PartialEq)]
pub enum Lit {
    Str(String),
    Int(i64),
    /// A Float literal of a `static` (R-SND-7); a `-` before it is folded in by `static_def`.
    Float(f64),
    Bool(bool),
}

/// `impl Error for X { code: "...", retryable: false, personal: false }` (R-RES-1). The fields are
/// kept as written; the checker decides whether the required ones are present.
#[derive(Debug, Clone, PartialEq)]
pub struct ErrorImpl {
    pub type_name: String,
    pub line: usize,
    pub fields: Vec<(String, Lit)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Type {
    pub name: String,
    pub args: Vec<Type>,
    /// For `borrow[b] T`: the parameter the borrow comes from (R-OWN-4). `None` otherwise.
    pub source: Option<String>,
    /// For `T@a`: the arena the value lives in (R-REG-1). `T@` with no name is written in a struct
    /// field and means the arena of the value that holds it (R-REG-5, `Cell[T]@`). `None` otherwise.
    pub region: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub name: String,
    pub ty: Type,
    /// Written unmarked in a `// modes: new` file and unique-kind: a read parameter (internal `borrow`), set by
    /// `types::normalise_modes`. Diagnostics say `write own` for it (D4).
    pub read: bool,
}

/// `@name(key: value, ...)` written before an item (GRAMMAR.ebnf `Attribute`, `AttrArg`; R-META-1). Lane 221: only a `fn`
/// item takes attributes, and the only registered one is the toolchain's `@foreign` (DECISIONS 116.183 D1); the checker
/// matches each attribute against its schema (E0707).
#[derive(Debug, Clone, PartialEq)]
pub struct Attr {
    pub name: String,
    pub args: Vec<AttrArg>,
    pub line: usize,
}

/// One argument of an attribute: `key: value`, or a bare value.
#[derive(Debug, Clone, PartialEq)]
pub struct AttrArg {
    pub key: Option<String>,
    pub value: AttrVal,
}

/// An attribute value: a literal, or a dotted name (`Zlib`, `a.b`).
#[derive(Debug, Clone, PartialEq)]
pub enum AttrVal {
    Lit(Lit),
    Path(Vec<String>),
    /// A list of provider names, or port => provider pairs.
    Providers(Vec<(String, Option<String>)>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct FnDef {
    pub name: String,
    /// Owning package name (`world.files[i].pkg`), populated by `loader::load_program` (`B-1449`, empty for standalone/synthetic fns).
    pub pkg: String,
    /// The file is `// modes: new`: an unmarked parameter of a unique-kind type is read (D1, D3).
    pub read_default: bool,
    /// `[T: A + B, U]` after the name (lane 035 S1): the type parameters, with their trait bounds. Empty when not generic.
    pub tparams: Vec<TypeParam>,
    pub is_pub: bool,
    /// `idempotent fn`: may be retried (R-SND-5, R-SND-8).
    pub idempotent: bool,
    /// `nocancel fn`: written to suppress cancellation checks, which is E0802 (R-CAN-2).
    pub nocancel: bool,
    pub params: Vec<Param>,
    pub ret: Option<Type>,
    /// `fn f(x: Int) = expr;` without a return type: the checker infers it and `main.rs` writes it into `ret`.
    pub infer_ret: bool,
    /// `None` when no `with` clause was written. For a public function this
    /// means "no effects"; for a private function the effects are inferred.
    pub effects: Option<Vec<String>>,
    pub body: Block,
    /// The attributes written before the function (lane 221); empty for most functions.
    pub attrs: Vec<Attr>,
    /// `;` was written in place of the body (lane 221: a `@foreign` function with no stand-in); `body` is the generated stop.
    pub bodyless: bool,
    /// Lane 919 (B-2202): the function is a method of an `impl Trait for Type` item (set by `trait_impl`, kept by every clone).
    /// The engines do not pass a `borrow` parameter of such a function in/out (`types::cell_set_params` skips it), whatever its
    /// name is. False for a plain function, a `Convert` method, an `on_unwind` clause and a generated function.
    pub impl_method: bool,
    pub line: usize,
}

impl FnDef {
    /// The `@foreign` attribute, if written (lane 221).
    pub fn foreign_attr(&self) -> Option<&Attr> {
        self.attrs.iter().find(|a| a.name == "foreign")
    }
    /// The value of `key:` in `@foreign`.
    pub fn foreign_arg(&self, key: &str) -> Option<&AttrVal> {
        self.foreign_attr()?.args.iter().find(|a| a.key.as_deref() == Some(key)).map(|a| &a.value)
    }
    /// `lib: X` of `@foreign`, when it is one name.
    pub fn foreign_lib(&self) -> Option<&str> {
        match self.foreign_arg("lib")? {
            AttrVal::Path(p) if p.len() == 1 => Some(p[0].as_str()),
            _ => None,
        }
    }
    /// The C symbol a `@foreign` function calls: `symbol: "..."`, else the function's own name.
    pub fn foreign_symbol(&self) -> Option<String> {
        self.foreign_attr()?;
        match self.foreign_arg("symbol") {
            Some(AttrVal::Lit(Lit::Str(s))) => Some(s.clone()),
            _ => Some(self.name.clone()),
        }
    }
    /// The `@export` attribute, if written (`B-2389`, lane 184).
    pub fn export_attr(&self) -> Option<&Attr> {
        self.attrs.iter().find(|a| a.name == "export")
    }
    /// The value of `key:` in `@export`.
    pub fn export_arg(&self, key: &str) -> Option<&AttrVal> {
        self.export_attr()?.args.iter().find(|a| a.key.as_deref() == Some(key)).map(|a| &a.value)
    }
    /// The exported C symbol (`symbol: "..."`) of `@export`, when present as a string literal.
    pub fn export_symbol(&self) -> Option<&str> {
        match self.export_arg("symbol")? {
            AttrVal::Lit(Lit::Str(s)) => Some(s.as_str()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    /// Final expression without a trailing `;`; the block's value.
    pub tail: Option<Box<Expr>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    Let { name: String, ty: Option<Type>, value: Expr, line: usize },
    Expr(Expr),
    Return(Expr, usize),
    /// `discard e;`: evaluates `e` and drops the value (R-RES-4).
    Discard(Expr),
    /// `x.a.b = v;`: assignment to a field along a path from a variable (R-OWN-1). `path` is `[a, b]`.
    Assign { base: String, path: Vec<String>, value: Expr, line: usize },
    /// `v[i] = e;`, `v[i].f = e;`, `s.slots[i] = e;`, or `s.a.slots[i].f = e;`: a write to element `index` of the `Vec`
    /// at `base.vec_path` (empty for `v[i] = e`). `path` is the field path inside the element; empty for `v[i] = e`.
    IndexAssign { base: String, vec_path: Vec<String>, index: Expr, path: Vec<String>, value: Expr, line: usize },
    /// `let (tx, rx) = channel(n, policy);`: both ends of one channel (R-CHN-3, F40).
    LetPair { tx: String, rx: String, value: Expr, line: usize },
    /// `let T { a, b, .. } = x;`: field destructuring; it consumes the owner `x` (R-OWN-11).
    /// `rest` is set by `..`, which drops the other fields.
    LetFields { ty: String, fields: Vec<String>, rest: bool, value: Expr, line: usize },
    /// `var x = e;` or `var x: T = e;`: a mutable local (R-VAR-1). Never constant-folded.
    Var { name: String, ty: Option<Type>, value: Expr, line: usize },
    /// `x = e;`: assignment to a var by its plain name (R-VAR-2).
    SetVar { name: String, value: Expr, line: usize },
    /// `while cond { body }`: the condition is Bool and the body has unit value (R-LOP-1).
    While { cond: Expr, body: Block, line: usize },
    /// `break;`: leaves the innermost `while` (R-LOP-2).
    Break(usize),
    /// `continue;`: starts the next iteration of the innermost `while` (R-LOP-4).
    Continue(usize),
}

/// One arm of a `match`: a pattern, then an expression (R-MAT-1).
#[derive(Debug, Clone, PartialEq)]
pub struct Arm {
    pub pat: Pat,
    pub body: Expr,
    pub line: usize,
}

/// A match pattern: `_`, a binding name for the whole value, `Enum::V(a, b)` (also `Enum::W`), or
/// `Ok(x)` / `Err(e)` (written with `ty` = `Result`). A payload binder is a name or `_`.
#[derive(Debug, Clone, PartialEq)]
pub enum Pat {
    Wild,
    Bind(String),
    Variant { ty: String, name: String, binds: Vec<String> },
    /// `0`, `-1`, `"quit"`, `true` in a `match` arm. The site is the integer type the checker gives a number pattern.
    /// `lower.rs` turns a `match` with literal arms into `if` and `==`, so the backends never see this form.
    Lit(Lit, IntSite),
    /// `E::A | E::B` (lane 153, P1): alternatives of a `match` arm, or inside a payload slot. Only the parser and
    /// `patlower.rs` see it: the pass runs first in the front end and leaves flat patterns.
    Or(Vec<Pat>),
    /// A variant whose payload slots are not all plain binders: `Err(Why::NoUnit)`, `Outer::W(Bad)`, `Some(0)` (lane 153,
    /// P2). Same life as `Or`. A slot is `Wild`, `Bind`, `Lit`, a variant (`Variant` or `Nest`) or an `Or`.
    Nest { ty: String, name: String, subs: Vec<Pat> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub line: usize,
    pub kind: ExprKind,
}

#[derive(Debug, Clone, PartialEq, Copy)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    /// `%`: the remainder, truncating like `/` (R-OPS-1).
    Rem,
    Eq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    /// `&&` and `||`: Bool operands, the right one evaluated only when needed (R-OPS-2).
    And,
    Or,
    /// `&`, `|`, `^`: integer operands of one type (R-OPS-3).
    BitAnd,
    BitOr,
    BitXor,
    /// `<<` and `>>`: the left operand's type; the count is any integer, range-checked (R-OPS-4).
    Shl,
    Shr,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SelectArmKind {
    Recv { bind: String, chan: Expr },
    Send { chan: Expr, val: Expr },
    CtxDone { bind: String, ctx: Expr },
    After(Expr),
    Default,
}

impl SelectArmKind {
    pub fn bind(&self) -> Option<&str> {
        match self {
            SelectArmKind::Recv { bind, .. } | SelectArmKind::CtxDone { bind, .. } => Some(bind.as_str()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SelectArm {
    pub line: usize,
    pub kind: SelectArmKind,
    pub body: Expr,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    Int(i64, IntSite),
    /// `3.14`: a `Float` literal.
    Float(f64),
    Str(String),
    Bool(bool),
    Var(String),
    /// `inst` is set by the checker when `name` is a generic function (lane 035 S1): the type arguments of the call.
    Call { name: String, args: Vec<Expr>, inst: InstSite },
    Spawn { name: String, args: Vec<Expr> },
    /// `ty` is the operand type (arithmetic results and comparisons alike).
    Binary { op: BinOp, lhs: Box<Expr>, rhs: Box<Expr>, ty: IntSite },
    Neg(Box<Expr>, IntSite),
    /// `!e` on a Bool (R-OPS-2).
    Not(Box<Expr>),
    /// `~e` on an integer: bitwise complement in the operand's width (R-OPS-3).
    BitNot(Box<Expr>, IntSite),
    /// `e?`: unwrap `Ok`, or return `Err` from the enclosing function. The site holds the
    /// `convert` function applied to the error, when the types differ (R-RES-3).
    Try(Box<Expr>, ConvSite),
    If { cond: Box<Expr>, then: Block, els: Option<Block> },
    Block(Block),
    /// `try { ... }`: a Result expression; `?` inside exits the block (R-RES-2).
    TryBlock(Block),
    /// `with x = e { b }` (R-OWN-12): the resource `e` yields is `x` inside `b` only, and every exit of `b` where `x` is
    /// still open closes it. A close error leaves as a `?` written at the `with` would; `conv` is the `convert` it goes
    /// through, set by the checker. Written only at the start of a statement or as a block's tail.
    With { name: String, value: Box<Expr>, body: Block, conv: ConvSite },
    /// `Name { f: e, ... }`: a struct literal.
    StructLit { name: String, fields: Vec<(String, Expr)> },
    /// `e.f`: field access.
    Field { base: Box<Expr>, name: String },
    /// `arena a { ... }` or `arena a budget N { ... }`: a region; values allocated `in a` are freed when the block
    /// ends (R-REG-1). `budget` is the byte cap of the region (R-REG-6); `None` is an unbudgeted region.
    Arena { name: String, budget: Option<Box<Expr>>, block: Block },
    /// `T.new_in(a, f: e, ...)`: a value allocated in arena `a` (R-REG-1). Only the fields written are set.
    NewIn { ty: String, region: String, fields: Vec<(String, Expr)> },
    /// `decode[T](raw)`: the typed value of untyped input (R-DER-7).
    Decode { target: Type, arg: Box<Expr> },
    /// `e.m(args)`: a method call (`close` R-OWN-7, `join` R-SCP-1, `set` R-REG-5 on a `Cell`). `site` is the
    /// user trait method it resolves to (R-TRT-1), set by the checker; `mono.rs` makes it a plain call.
    Method { recv: Box<Expr>, name: String, args: Vec<Expr>, site: TraitSite },
    /// `Name::Variant(args)` or `Name::Variant`: an enum value.
    Variant { ty: String, name: String, args: Vec<Expr> },
    /// `T::m(args)` where `T` is a type parameter of the enclosing function (lane 283): a call of a trait method with no
    /// receiver. `site` is the `Trait::m[T]` it resolves to, set by the checker; `mono.rs` makes it a plain call.
    StaticCall { ty: String, name: String, args: Vec<Expr>, site: TraitSite },
    /// `match e { pat => expr, ... }` (R-MAT-1, R-MAT-2).
    Match { scrut: Box<Expr>, arms: Vec<Arm> },
    /// `select { arm, ... }` (R-SEL-1..4).
    Select { line: usize, arms: Vec<SelectArm> },
    /// `x is p` / `x is not p` (R-MAT-6, R-MAT-7): a Bool; the checker lowers it to a `match` (`lower_is`).
    Is { scrut: Box<Expr>, pat: Pat, negated: bool },
    /// `[e1, e2, ...]`: a fresh `Vec` of the elements (Vec stage A). `[]` takes its element type from its binding.
    VecLit(Vec<Expr>),
    /// `v[i]`: the element at index `i` of a `Vec` (Vec stage A). Checked at run time (E1410).
    Index { base: Box<Expr>, index: Box<Expr> },
}

const KEYWORDS: &[&str] = &[
    "fn", "pub", "with", "let", "return", "if", "else", "true", "false", "spawn", "discard", "impl",
    "for", "struct", "enum", "resource", "try", "static", "idempotent", "nocancel", "var", "while", "break",
    "match", "continue", "is", "trait", "sealed", "dyn", "bench", "select",
];

/// The body of a `@foreign` function that has no stand-in: a `__unit` record of kind "foreign" (main.rs prints its text) and
/// `exit(1)`, a run-time stop with no E-code (lane 221). Lane 315: also the body a function gets when its signature names a
/// foreign handle, because the interpreter has no representation of a handle.
fn foreign_stop_body(name: &str, line: usize) -> Block {
    let call = |name: &str, args: Vec<Expr>| Stmt::Expr(Expr { line, kind: ExprKind::Call { name: name.to_string(), args, inst: inst_site() } });
    let msg = Expr { line, kind: ExprKind::Str(format!("foreign function `{}` has no stand-in body; run it with --run-c", name)) };
    let code = Expr { line, kind: ExprKind::Int(1, int_site()) };
    let stop = Expr { line, kind: ExprKind::Call { name: "exit".to_string(), args: vec![code], inst: inst_site() } };
    let kind = |s: &str| Expr { line, kind: ExprKind::Str(s.to_string()) };
    let at = Expr { line, kind: ExprKind::Int(line as i64, int_site()) };
    Block { stmts: vec![call("__unit", vec![kind("foreign"), msg, kind("stop"), at])], tail: Some(Box::new(stop)) }
}

/// Lane 315 (D1): a type mentions a foreign handle in its name or arguments (`H`, `borrow H`, `Option[H]`).
fn mentions_handle(t: &Type, handles: &HashSet<&str>) -> bool {
    handles.contains(t.name.as_str()) || t.args.iter().any(|a| mentions_handle(a, handles))
}

/// `each x in ...` anywhere but as a cell of an `examples` row: `each` is no word there, so it is an unknown name (lane 131).
fn each_outside(line: usize) -> String {
    format!(
        "error[E1402]: unknown name `each` (R-TYP-2) at line {}\nhelp: `each` is written only as a cell of an `examples` row: `examples f {{ each n in 0..10 => true; }}` (R-TST-3)",
        line
    )
}

/// Precedence levels of `binary_at` (see there).
const COMPARE_LEVEL: usize = 2;
const UNARY_LEVEL: usize = 9;

/// Parses a source from line 1.
pub fn parse(src: &str) -> Result<Program, String> {
    parse_at(src, 1)
}


/// A word of a signature and where it is written (lane 119, `fix --modes`): char offsets into the source.
#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    pub text: String,
    pub start: usize,
    pub end: usize,
}

/// One parameter as written (lane 119, `fix --modes`): its parsed type (mode wrappers included, as in `Param::ty`)
/// and the spans the rewrite needs.
#[derive(Debug, Clone, PartialEq)]
pub struct ParamSite {
    /// The parameter name; `self` for a receiver; `#1`, `#2`, .. for a registry function type.
    pub name: String,
    /// Exactly the type pushed into the `FnDef` or the `RegistryDef`.
    pub ty: Type,
    /// The line of the parameter's first token.
    pub line: usize,
    pub receiver: bool,
    /// The first char of the parameter: its prefix word, else its name, else its type.
    pub start: usize,
    /// The first char of the name (`self` for a receiver); for a registry parameter, the start of its type.
    pub name_at: usize,
    /// The char after the last token of the type.
    pub end: usize,
    /// `own` or `var` written before the name (before the type in a registry function type).
    pub prefix: Option<Word>,
    /// `borrow`, `unique` or `var` written first in the type (`x: borrow T`), or the receiver's mode word
    /// (`borrow self`, `unique self`, `own self`, `var self`).
    pub mode: Option<Word>,
    /// `p` of `borrow[p] T` when written.
    pub source: Option<String>,
    /// The first char of the type after the mode word (after the `]` of `borrow[p]`); for a receiver the start of
    /// `self`; with no mode word the start of the type.
    pub inner_at: usize,
}

/// The return type as written (lane 119, `fix --modes`).
#[derive(Debug, Clone, PartialEq)]
pub struct RetSite {
    pub ty: Type,
    pub line: usize,
    /// The first char of the type (its mode word, if any).
    pub start: usize,
    pub end: usize,
    pub mode: Option<Word>,
    pub inner_at: usize,
}

/// One signature (lane 119, `fix --modes`): a function, an impl or trait method, or a registry's function type.
#[derive(Debug, Clone, PartialEq)]
pub struct SigSite {
    /// As written: `m`, not `Trait::m[Type]`; the registry's name for a registry.
    pub name: String,
    /// The line the parser stores in `FnDef::line` or `RegistryDef::line`.
    pub line: usize,
    pub tparams: Vec<String>,
    /// The implementing type in an impl, `Self` in a trait, `None` elsewhere.
    pub self_ty: Option<String>,
    /// The trait named by `impl Trait for Type`.
    pub impl_trait: Option<String>,
    /// A trait method signature.
    pub sig_only: bool,
    pub registry: bool,
    pub params: Vec<ParamSite>,
    pub ret: Option<RetSite>,
}

/// `parse`, and every signature with its spans (lane 119, `caiman-proto fix --modes`).
pub fn parse_sites(src: &str) -> Result<(Program, Vec<SigSite>), String> {
    parse_core(src, 1, 0).map(|(prog, _, sites)| (prog, sites))
}

/// Parses `src`, numbering its first line `first_line` (lane 158: one file of a loaded program).
pub fn parse_at(src: &str, first_line: usize) -> Result<Program, String> {
    parse_from(src, first_line, 0).map(|(prog, _)| prog)
}

/// `parse_at` with the `for` loop counter (R-LOP-4) starting at `for_start`; returns the counter after the file. The
/// loader threads it through the files of a program, so the hidden names of the loops are numbered as one parse would.
pub fn parse_from(src: &str, first_line: usize, for_start: usize) -> Result<(Program, usize), String> {
    parse_core(src, first_line, for_start).map(|(prog, n, _)| (prog, n))
}

/// The parser behind `parse_sites` (lane 119) and `parse_from` (lane 158): the program, the `for` counter after the
/// file and the signature sites (train T21).
fn parse_core(src: &str, first_line: usize, for_start: usize) -> Result<(Program, usize, Vec<SigSite>), String> {
    let toks = lex_at(src, first_line)?;
    let mut p = Parser {
        toks,
        pos: 0,
        for_count: for_start,
        in_test: false,
        stmt_head: None,
        stmt_block_end: None,
        self_ty: None,
        sig_only: false,
        read_default: modes_new(src),
        depth: 0,
        sites: Vec::new(),
        impl_trait: None,
        tparams_in_scope: Vec::new(),
        lam_count: 0,
        in_lambda: false,
        in_lambda_loop: false,
        row_cell_head: None,
    };
    let prog = p.program()?;
    Ok((prog, p.for_count, p.sites))
}

/// `// modes: new` among the leading comment and blank lines of the source (D1).
pub(crate) fn modes_new(src: &str) -> bool {
    for l in src.lines() {
        let t = l.trim();
        if t.is_empty() {
            continue;
        }
        if !t.starts_with("//") {
            break;
        }
        if t.trim_start_matches('/').trim() == "modes: new" {
            return true;
        }
    }
    false
}

struct Parser {
    toks: Vec<Token>,
    pos: usize,
    /// Counts the `for` loops parsed, so each desugared loop gets its own hidden names (R-LOP-4).
    for_count: usize,
    /// The token index where the current expression statement starts, and the index just after a block-like
    /// expression (`if`, `match`, `{ }`, `arena`) that starts it. A `-` right there begins the next statement
    /// (`if c { return 1; } -1`), not a subtraction.
    stmt_head: Option<usize>,
    stmt_block_end: Option<usize>,
    /// Inside a `test` block, where `check` is a statement keyword (elsewhere it is an ordinary name).
    in_test: bool,
    /// The type `self` names: the implementing type inside an `impl`, `Self` inside a `trait` (R-TRT-1).
    /// `None` outside both, where `self` is an ordinary name.
    self_ty: Option<String>,
    /// Inside a `trait`: a method is a signature ending in `;`, with no body.
    sig_only: bool,
    /// The source is `// modes: new` (D1): unmarked unique-kind parameters are read.
    read_default: bool,
    /// Current nesting of expressions, blocks and types (lane 068: the later passes recurse over the tree, so a hostile
    /// source of a few thousand nested levels overflowed the stack of the compiler).
    depth: usize,
    /// Every signature parsed so far, with its spans (lane 119, `fix --modes`). Recorded always, read by `parse_sites`.
    sites: Vec<SigSite>,
    /// The trait of the `impl Trait for Type` whose methods are being parsed (lane 119).
    impl_trait: Option<String>,
    /// The type parameters of the function being parsed: `T::m(...)` names a trait method, not a variant (lane 283).
    tparams_in_scope: Vec<String>,
    /// Counts Scala-form lambdas parsed in the file so each gets a unique synthetic id.
    lam_count: usize,
    /// True inside a lambda body: `return` is refused everywhere, and `break`/`continue` unless inside a nested loop.
    in_lambda: bool,
    /// True inside a `while` or `for` nested inside a lambda body.
    in_lambda_loop: bool,
    /// The token index where the cells of the current `examples` or `bench` row start (R-TST-3): a bare name written
    /// there is a cell and the `=>` after it is the row's arrow, never the arrow of a one-parameter lambda.
    row_cell_head: Option<usize>,
}

/// The deepest nesting the parser accepts (blocks, parentheses, prefix operators, types), and the longest chain of one
/// binary operator level (`a + b + c ...` is a left-leaning tree as deep as the chain is long).
const MAX_NEST: usize = 256;
const MAX_CHAIN: usize = 400;

enum ImplItem {
    Error(ErrorImpl),
    Convert(ConvertImpl, Option<FnDef>),
    Trait(TraitImpl, Vec<FnDef>),
}

impl Parser {
    fn peek(&self) -> &Tok {
        &self.toks[self.pos].tok
    }

    fn line(&self) -> usize {
        self.toks[self.pos].line
    }

    fn advance(&mut self) -> Tok {
        let t = self.toks[self.pos].tok.clone();
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
        t
    }

    fn describe(t: &Tok) -> String {
        match t {
            Tok::Ident(s) => format!("`{}`", s),
            Tok::Int(n) => format!("integer {}", n),
            Tok::Float(x) => format!("number {}", x),
            Tok::Str(s) => format!("string {:?}", s),
            Tok::Eof => "end of input".to_string(),
            other => {
                // The text as written: `)` and not `RParen` (lane 045: no internal token names in a message).
                let text = match other {
                    Tok::LParen => "(", Tok::RParen => ")", Tok::LBrace => "{", Tok::RBrace => "}", Tok::LBracket => "[",
                    Tok::RBracket => "]", Tok::Comma => ",", Tok::Colon => ":", Tok::ColonColon => "::", Tok::Dot => ".",
                    Tok::Semi => ";", Tok::Eq => "=", Tok::FatArrow => "=>", Tok::DotDot => "..", Tok::EqEq => "==",
                    Tok::NotEq => "!=", Tok::Lt => "<", Tok::Le => "<=", Tok::Shl => "<<", Tok::Gt => ">", Tok::Ge => ">=",
                    Tok::Shr => ">>", Tok::Plus => "+", Tok::Minus => "-", Tok::Star => "*", Tok::Slash => "/",
                    Tok::Percent => "%", Tok::Bang => "!", Tok::AndAnd => "&&", Tok::OrOr => "||", Tok::Amp => "&",
                    Tok::Pipe => "|", Tok::Caret => "^", Tok::Tilde => "~", Tok::Question => "?", Tok::At => "@",
                    _ => return format!("{:?}", other),
                };
                format!("`{}`", text)
            }
        }
    }

    fn err<T>(&self, expected: &str) -> Result<T, String> {
        Err(format!(
            "error: parse error at line {}: expected {}, found {}",
            self.line(),
            expected,
            Self::describe(self.peek())
        ))
    }

    fn expect(&mut self, want: Tok, label: &str) -> Result<(), String> {
        if *self.peek() == want {
            self.advance();
            Ok(())
        } else {
            self.err(label)
        }
    }

    /// `own` as a parameter prefix: `own` followed by a name or a type, so `own: Int` and the builtin `own(x)` do not match.
    fn own_prefix(&self) -> bool {
        self.is_kw("own") && matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Ident(_)))
    }

    fn is_kw(&self, kw: &str) -> bool {
        matches!(self.peek(), Tok::Ident(s) if s == kw)
    }

    fn eat_kw(&mut self, kw: &str) -> bool {
        if self.is_kw(kw) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn ident(&mut self, label: &str) -> Result<String, String> {
        match self.peek().clone() {
            Tok::Ident(s) if !KEYWORDS.contains(&s.as_str()) => {
                self.advance();
                Ok(s)
            }
            _ => self.err(label),
        }
    }

    /// A single module prefix before an upper-case type or constant.
    fn type_suffix_at(&self, dot: usize) -> bool {
        matches!(self.toks.get(dot).map(|t| &t.tok), Some(Tok::Dot))
            && matches!(self.toks.get(dot + 1).map(|t| &t.tok), Some(Tok::Ident(n)) if n.starts_with(|c: char| c.is_ascii_uppercase()))
    }

    fn type_ident(&mut self, label: &str) -> Result<String, String> {
        let mut name = self.ident(label)?;
        if self.type_suffix_at(self.pos) {
            self.advance();
            name.push('.');
            name.push_str(&self.ident(label)?);
        }
        Ok(name)
    }

    /// The token at `i` as a `Word` (lane 119, `fix --modes`).
    fn word(&self, i: usize) -> Word {
        let t = &self.toks[i];
        let text = match &t.tok {
            Tok::Ident(s) => s.clone(),
            _ => String::new(),
        };
        Word { text, start: t.start, end: t.end }
    }

    /// The mode word at the cursor, read as `ty_inner` reads it (lane 119, `fix --modes`): `borrow` or `unique`, with
    /// `[p]` after it, and `var` when `var_ok` (`x: var T`). Returns the word, its source and the index of the token
    /// after it. It only peeks: the type is still parsed by `ty`.
    fn mode_at(&self, var_ok: bool) -> Option<(Word, Option<String>, usize)> {
        let word = match self.peek() {
            Tok::Ident(w) if w == "borrow" || w == "unique" || (var_ok && w == "var") => self.word(self.pos),
            _ => return None,
        };
        let mut next = self.pos + 1;
        let mut source = None;
        if word.text != "var" && matches!(self.toks.get(next).map(|t| &t.tok), Some(Tok::LBracket)) {
            if let (Some(Tok::Ident(s)), Some(Tok::RBracket)) =
                (self.toks.get(next + 1).map(|t| &t.tok), self.toks.get(next + 2).map(|t| &t.tok))
            {
                source = Some(s.clone());
                next += 3;
            }
        }
        Some((word, source, next))
    }

    /// A return type as written (lane 119, `fix --modes`).
    fn ret_site(&mut self) -> Result<RetSite, String> {
        let at = self.pos;
        let mode = self.mode_at(false);
        let inner_at = self.toks[mode.as_ref().map_or(at, |m| m.2)].start;
        let ty = self.ty()?;
        Ok(RetSite {
            ty,
            line: self.toks[at].line,
            start: self.toks[at].start,
            end: self.toks[self.pos - 1].end,
            mode: mode.map(|m| m.0),
            inner_at,
        })
    }

    /// `@name(key: value, ...)` before an item (lane 221, GRAMMAR.ebnf `Attribute`): zero or more, each an `@`, a name and,
    /// when `(` follows, the arguments up to `)` (a trailing comma is allowed). A key is a name followed by `:`.
    fn provider_path(&mut self) -> Result<String, String> {
        let mut name = self.ident("a provider or port name")?;
        if *self.peek() == Tok::Dot {
            self.advance();
            name.push('.');
            name.push_str(&self.ident("an item name")?);
        }
        Ok(name)
    }

    fn attrs(&mut self) -> Result<Vec<Attr>, String> {
        let mut out = Vec::new();
        while *self.peek() == Tok::At {
            let line = self.line();
            self.advance();
            let name = self.ident("an attribute name after `@`")?;
            let mut args = Vec::new();
            if *self.peek() == Tok::LParen {
                self.advance();
                while *self.peek() != Tok::RParen {
                    let key = match self.peek().clone() {
                        Tok::Ident(k) if matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Colon)) => {
                            self.advance();
                            self.advance();
                            Some(k)
                        }
                        _ => None,
                    };
                    let value = match self.peek().clone() {
                        Tok::LBracket if matches!(name.as_str(), "wire_root" | "wire_test") => {
                            self.advance();
                            let mut items = Vec::new();
                            while *self.peek() != Tok::RBracket {
                                let item = self.provider_path()?;
                                let target = if *self.peek() == Tok::FatArrow {
                                    self.advance();
                                    Some(self.provider_path()?)
                                } else { None };
                                items.push((item, target));
                                if *self.peek() != Tok::Comma { break; }
                                self.advance();
                            }
                            self.expect(Tok::RBracket, "`]`")?;
                            AttrVal::Providers(items)
                        }
                        Tok::Str(s) => {
                            self.advance();
                            AttrVal::Lit(Lit::Str(s))
                        }
                        Tok::Int(n) => {
                            self.advance();
                            AttrVal::Lit(Lit::Int(n))
                        }
                        Tok::Ident(s) if s == "true" || s == "false" => {
                            self.advance();
                            AttrVal::Lit(Lit::Bool(s == "true"))
                        }
                        Tok::Ident(_) => {
                            let mut path = vec![self.ident("a name")?];
                            while *self.peek() == Tok::Dot {
                                self.advance();
                                path.push(self.ident("a name after `.`")?);
                            }
                            AttrVal::Path(path)
                        }
                        _ => return self.err("an attribute value (a string, an integer, `true`, `false` or a name)"),
                    };
                    args.push(AttrArg { key, value });
                    if *self.peek() == Tok::Comma {
                        self.advance();
                    } else {
                        break;
                    }
                }
                self.expect(Tok::RParen, "`)`")?;
            }
            out.push(Attr { name, args, line });
        }
        Ok(out)
    }

    fn program(&mut self) -> Result<Program, String> {
        let mut fns = Vec::new();
        let mut impls = Vec::new();
        let mut converts = Vec::new();
        let mut structs = Vec::new();
        let mut enums = Vec::new();
        let mut statics = Vec::new();
        let mut tests = Vec::new();
        let mut examples = Vec::new();
        let mut benches = Vec::new();
        let mut traits = Vec::new();
        let mut trait_impls = Vec::new();
        let mut registries = Vec::new();
        while *self.peek() != Tok::Eof {
            // `pub` before a type declaration is not written: a type is visible through the manifest's `exposes`
            // (DECISIONS 116.157 V2). Before `fn` it belongs to the function.
            if self.is_kw("pub") && self.next_is_type_decl() {
                return Err(format!(
                    "error: parse error at line {}: `pub` is not written on a type: a type is visible to other packages when the package lists it in `exposes` (caiman.toml); remove `pub`",
                    self.line()
                ));
            }
            if self.is_kw("impl") {
                match self.impl_def()? {
                    ImplItem::Error(e) => impls.push(e),
                    ImplItem::Convert(c, method) => {
                        converts.push(c);
                        fns.extend(method);
                    }
                    ImplItem::Trait(t, methods) => {
                        trait_impls.push(t);
                        fns.extend(methods);
                    }
                }
            } else if self.is_kw("trait") || (self.is_kw("sealed") && matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Ident(s)) if s == "trait")) {
                traits.push(self.trait_def()?);
            } else if self.is_kw("enum") || (self.is_kw("unique") && matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Ident(s)) if s == "enum")) {
                enums.push(self.enum_def()?);
            } else if self.is_kw("struct") || self.is_kw("unique") || self.is_kw("resource") {
                let (s, unwind) = self.struct_def(Vec::new())?;
                structs.push(s);
                fns.extend(unwind);
            } else if self.is_kw("static") {
                statics.push(self.static_def()?);
            } else if self.is_kw("registry") && matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Ident(_))) {
                registries.push(self.registry_def()?);
            } else if self.is_kw("test") && matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Str(_))) {
                tests.push(self.test_def()?);
            } else if self.is_kw("examples") && matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Ident(_))) {
                examples.push(self.examples_def()?);
            } else if self.is_kw("bench") && matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Ident(_))) {
                benches.push(self.bench_def()?);
            } else if *self.peek() == Tok::At {
                // Lane 221: attributes before a `fn` (`@foreign`, DECISIONS 116.183 D1). Lane 315: and before a `struct`, a
                // `resource type` (a foreign handle, `@foreign`) and an `enum` (so `@repr(c)` on it is refused by the checker).
                let attrs = self.attrs()?;
                if self.is_kw("trait") || self.is_kw("sealed") {
                    if attrs.len() != 1 || attrs[0].name != "pure" || !attrs[0].args.is_empty() {
                        return Err(format!("error[E0707]: a trait accepts only `@pure` without arguments at line {}", attrs[0].line));
                    }
                    let mut tr = self.trait_def()?;
                    for method in &mut tr.methods {
                        if !method.attrs.iter().any(|a| a.name == "pure") {
                            method.attrs.extend(attrs.clone());
                        }
                    }
                    traits.push(tr);
                } else if self.is_kw("enum") || (self.is_kw("unique") && matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Ident(s)) if s == "enum")) {
                    // No attribute applies to an enum: the parser refuses it here (EnumDef carries none), `@repr(c)` by name.
                    if let Some(a) = attrs.first() {
                        return Err(if a.name == "repr" {
                            format!("error[E1505]: `@repr(c)` on the enum `{}`: an enum is a tag over its variants and has no C layout (R-CTX-5) at line {}", self.enum_name_ahead(), a.line)
                        } else {
                            format!("error[E0707]: unregistered attribute `@{}` on the enum `{}` (R-CTX-5) at line {}", a.name, self.enum_name_ahead(), a.line)
                        });
                    }
                    enums.push(self.enum_def()?);
                } else if self.is_kw("struct") || self.is_kw("unique") || self.is_kw("resource") {
                    let (s, unwind) = self.struct_def(attrs)?;
                    structs.push(s);
                    fns.extend(unwind);
                } else {
                    fns.push(self.fn_def_attrs(attrs)?);
                }
            } else {
                fns.push(self.fn_def()?);
            }
        }
        // Lane 315 (D1): a handle exists only in C, so a `@foreign` function that takes or returns one stops the interpreter with the
        // no-stand-in message even when a body was written (the C backend ignores the body of every `@foreign` function).
        let handles: HashSet<&str> = structs.iter().filter(|s| s.is_handle()).map(|s| s.name.as_str()).collect();
        if !handles.is_empty() {
            let names: Vec<usize> = (0..fns.len())
                .filter(|&i| fns[i].foreign_attr().is_some() && !fns[i].bodyless && (fns[i].params.iter().any(|p| mentions_handle(&p.ty, &handles)) || fns[i].ret.as_ref().map_or(false, |r| mentions_handle(r, &handles))))
                .collect();
            for i in names {
                fns[i].body = foreign_stop_body(&fns[i].name, fns[i].line);
                fns[i].bodyless = true;
            }
        }
        Ok(Program { fns, impls, converts, traits, trait_impls, structs, enums, statics, tests, examples, benches, registries, imported_from: 0 })
    }

    /// `registry NAME: Registry[K, fn(P, ..): R with E, ..] { 1 => f, 2 => g };` (lane 035 S6, R-TRT-11). The function
    /// type is read here only; a key that is not an integer literal is parsed and rejected by `mono::lower_registries`.
    fn registry_def(&mut self) -> Result<RegistryDef, String> {
        let line = self.line();
        self.advance();
        let name = self.ident("registry name")?;
        self.expect(Tok::Colon, "`:`")?;
        if !self.eat_kw("Registry") {
            return self.err("`Registry[K, fn(...): R]`");
        }
        self.expect(Tok::LBracket, "`[`")?;
        let key = self.ty()?;
        self.expect(Tok::Comma, "`,`")?;
        if !self.eat_kw("fn") {
            return self.err("`fn(...)`, the function type of the entries");
        }
        self.expect(Tok::LParen, "`(`")?;
        let mut params = Vec::new();
        let mut param_sites = Vec::new();
        if *self.peek() != Tok::RParen {
            loop {
                // `fn(own Bytes): Int` takes the value (D2); a plain `Bytes` reads (D3).
                let first = self.pos;
                let prefix = self.own_prefix();
                if prefix {
                    self.advance();
                }
                let ty_at = self.pos;
                let type_mode = self.mode_at(false);
                let inner_at = self.toks[type_mode.as_ref().map_or(ty_at, |m| m.2)].start;
                let ty = if prefix {
                    let inner = self.ty()?;
                    Type { name: "own".to_string(), args: vec![inner], source: None, region: None }
                } else {
                    self.ty()?
                };
                param_sites.push(ParamSite {
                    name: format!("#{}", params.len() + 1),
                    ty: ty.clone(),
                    line: self.toks[first].line,
                    receiver: false,
                    start: self.toks[first].start,
                    name_at: self.toks[ty_at].start,
                    end: self.toks[self.pos - 1].end,
                    prefix: prefix.then(|| self.word(first)),
                    mode: type_mode.as_ref().map(|m| m.0.clone()),
                    source: type_mode.and_then(|m| m.1),
                    inner_at,
                });
                params.push(ty);
                if *self.peek() == Tok::Comma {
                    self.advance();
                } else {
                    break;
                }
            }
        }
        self.expect(Tok::RParen, "`)`")?;
        self.expect(Tok::Colon, "`:` and the result type")?;
        let ret_site = self.ret_site()?;
        let ret = ret_site.ty.clone();
        // The `with` list of the function type ends at the `]` of `Registry[...]`, so it must be the last argument.
        let mut effects = Vec::new();
        if self.eat_kw("with") {
            effects.push(self.ident("effect name")?);
            while *self.peek() == Tok::Comma {
                self.advance();
                effects.push(self.ident("effect name")?);
            }
        }
        self.expect(Tok::RBracket, "`]`")?;
        self.expect(Tok::LBrace, "`{`")?;
        let mut entries = Vec::new();
        while *self.peek() != Tok::RBrace {
            let eline = self.line();
            let k = match self.peek().clone() {
                Tok::Int(n) => {
                    self.advance();
                    Lit::Int(n)
                }
                Tok::Str(s) => {
                    self.advance();
                    Lit::Str(s)
                }
                Tok::Ident(s) if s == "true" || s == "false" => {
                    self.advance();
                    Lit::Bool(s == "true")
                }
                _ => return self.err("a key literal"),
            };
            self.expect(Tok::FatArrow, "`=>`")?;
            let f = self.ident("a function name")?;
            entries.push((k, f, eline));
            if *self.peek() == Tok::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(Tok::RBrace, "`}`")?;
        self.expect(Tok::Semi, "`;`")?;
        self.sites.push(SigSite {
            name: name.clone(),
            line,
            tparams: Vec::new(),
            self_ty: None,
            impl_trait: None,
            sig_only: false,
            registry: true,
            params: param_sites,
            ret: Some(ret_site),
        });
        Ok(RegistryDef { name, read_default: self.read_default, key, params, ret, effects, entries, line })
    }

    fn type_params(&mut self) -> Result<Vec<TypeParam>, String> {
        // `[T: Ord, U: A + B]`: the type parameters of a generic function (lane 035 S1).
        let mut tparams = Vec::new();
        if *self.peek() == Tok::LBracket {
            self.advance();
            loop {
                let tname = self.ident("a type parameter name")?;
                if *self.peek() == Tok::LBracket {
                    return Err(format!(
                        "error[E0601]: type parameter `{}` cannot have higher-kinded parameters `[...]`; Caiman type parameters have kind * (R-TRT-7) at line {}",
                        tname,
                        self.line()
                    ));
                }
                let mut bounds = Vec::new();
                if *self.peek() == Tok::Colon {
                    self.advance();
                    let bound = self.type_ident("a trait name after `:`")?;
                    bounds.push(self.applied_name(bound)?);
                    while *self.peek() == Tok::Plus {
                        self.advance();
                        let bound = self.type_ident("a trait name after `+`")?;
                        bounds.push(self.applied_name(bound)?);
                    }
                }
                tparams.push(TypeParam { name: tname, bounds });
                if *self.peek() == Tok::Comma {
                    self.advance();
                } else {
                    break;
                }
            }
            self.expect(Tok::RBracket, "`]`")?;
        }
        Ok(tparams)
    }

    fn type_args(&mut self) -> Result<Vec<Type>, String> {
        let mut args = Vec::new();
        if *self.peek() == Tok::LBracket {
            self.advance();
            loop {
                args.push(self.ty()?);
                if *self.peek() != Tok::Comma {
                    break;
                }
                self.advance();
            }
            self.expect(Tok::RBracket, "`]`")?;
        }
        Ok(args)
    }

    // Constructor and pattern heads are names in the AST. Keep the arguments until
    // monomorphization, including any parameters of the surrounding function.
    fn applied_name(&mut self, name: String) -> Result<String, String> {
        let args = self.type_args()?;
        if args.is_empty() {
            return Ok(name);
        }
        Ok(crate::mono::instance_name(&name, &args))
    }

    /// `trait Name { fn m(self): T; ... }` (R-TRT-1): method signatures, each ended by `;`.
    fn trait_def(&mut self) -> Result<TraitDef, String> {
        let line = self.line();
        let sealed = self.eat_kw("sealed");
        self.expect_kw("trait")?;
        let name = self.ident("trait name")?;
        let tparams = self.type_params()?;
        let send = if *self.peek() == Tok::Colon {
            self.advance();
            self.expect_kw("Send")?;
            true
        } else {
            false
        };
        self.expect(Tok::LBrace, "`{`")?;
        let saved_self = self.self_ty.replace("Self".to_string());
        let saved_sig = std::mem::replace(&mut self.sig_only, true);
        let mut methods = Vec::new();
        while *self.peek() != Tok::RBrace {
            methods.push(self.fn_def()?);
        }
        self.sig_only = saved_sig;
        self.self_ty = saved_self;
        self.expect(Tok::RBrace, "`}`")?;
        Ok(TraitDef { send, tparams, name, methods, line, sealed })
    }

    /// `impl Trait for Type { fn m(self): T { ... } }` for a user trait (R-TRT-1). Each method is renamed
    /// `Trait::m[Type]`, the name the checker resolves a call to.
    fn trait_impl(&mut self, line: usize) -> Result<ImplItem, String> {
        let tparams = self.type_params()?;
        let trait_name = self.type_ident("trait name")?;
        let trait_args = self.type_args()?;
        if !self.eat_kw("for") {
            return self.err("`for`");
        }
        let type_name = self.type_ident("type name")?;
        let for_ty = Type { name: type_name.clone(), args: self.type_args()?, source: None, region: None };
        self.expect(Tok::LBrace, "`{`")?;
        self.self_ty = Some(type_name.clone());
        self.impl_trait = Some(trait_name.clone());
        let mut methods = Vec::new();
        let mut names = Vec::new();
        while *self.peek() != Tok::RBrace {
            let mut f = self.fn_def()?;
            names.push(f.name.clone());
            f.name = format!("{}::{}[{}]", trait_name, f.name, type_name);
            f.impl_method = true;
            methods.push(f);
        }
        self.self_ty = None;
        self.impl_trait = None;
        self.expect(Tok::RBrace, "`}`")?;
        Ok(ImplItem::Trait(TraitImpl { tparams, trait_args, for_ty, trait_name, type_name, line, methods: names }, methods))
    }

    /// `test "name" { ... }` (R-TST-1).
    fn test_def(&mut self) -> Result<TestDef, String> {
        let line = self.line();
        self.expect_kw("test")?;
        let name = match self.advance() {
            Tok::Str(s) => s,
            _ => return self.err("a test name"),
        };
        let saved = std::mem::replace(&mut self.in_test, true);
        let body = self.block();
        self.in_test = saved;
        Ok(TestDef { name, body: body?, line })
    }

    /// `examples f { cells => want; ... }` (R-TST-3). `cells` is one expression or a parenthesised list.
    fn examples_def(&mut self) -> Result<ExamplesDef, String> {
        self.rows_def("examples", false)
    }

    /// `bench f { cells [=> want]; ... }` (lane 049): the `examples` rows, with the `=> want` part optional.
    fn bench_def(&mut self) -> Result<ExamplesDef, String> {
        self.rows_def("bench", true)
    }

    fn rows_def(&mut self, kw: &str, want_optional: bool) -> Result<ExamplesDef, String> {
        let line = self.line();
        self.expect_kw(kw)?;
        let func = self.ident("function name")?;
        self.expect(Tok::LBrace, "`{`")?;
        let mut rows = Vec::new();
        while *self.peek() != Tok::RBrace {
            let rline = self.line();
            let (cells, each) = self.example_cells(kw == "examples")?;
            if want_optional && *self.peek() == Tok::Semi {
                self.advance();
                rows.push(ExRow { cells, want: Want::Nothing, line: rline, each });
                continue;
            }
            self.expect(Tok::FatArrow, "`=>`")?;
            let want = if self.eat_kw("is") {
                Want::Is(self.pattern()?)
            } else if self.eat_kw("panics") {
                match self.peek().clone() {
                    Tok::Str(s) => {
                        self.advance();
                        Want::Panics(Some(s))
                    }
                    _ => Want::Panics(None),
                }
            } else {
                Want::Value(self.expr()?)
            };
            self.expect(Tok::Semi, "`;`")?;
            rows.push(ExRow { cells, want, line: rline, each });
        }
        self.expect(Tok::RBrace, "`}`")?;
        Ok(ExamplesDef { func, rows, line })
    }

    /// `each x in`: the start of an `each` cell, known by position (an identifier, then `in`), never by a word list.
    fn each_start(&self) -> bool {
        self.is_kw("each")
            && matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Ident(_)))
            && matches!(self.toks.get(self.pos + 2).map(|t| &t.tok), Some(Tok::Ident(s)) if s == "in")
    }

    /// `each x in LO..HI [where f]` or `each x in [v, ...] [where f]` (lane 131). Outside an `examples` row it is an
    /// unknown name (E1402): `each` is no word of the language there.
    fn each_cell(&mut self, allowed: bool) -> Result<EachCell, String> {
        let line = self.line();
        if !allowed {
            return Err(each_outside(line));
        }
        self.advance();
        let var = self.ident("`each` variable")?;
        self.advance();
        let set = if *self.peek() == Tok::LBracket {
            self.advance();
            let mut vals = Vec::new();
            while *self.peek() != Tok::RBracket {
                vals.push(self.expr()?);
                if *self.peek() != Tok::Comma {
                    break;
                }
                self.advance();
            }
            self.expect(Tok::RBracket, "`]`")?;
            EachSet::List(vals)
        } else {
            let lo = self.signed_int("an integer for the `each` range start")?;
            self.expect(Tok::DotDot, "`..`")?;
            EachSet::Range(lo, self.signed_int("an integer for the `each` range end")?)
        };
        let guard = if self.eat_kw("where") { Some(self.ident("a function name after `where`")?) } else { None };
        Ok(EachCell { var, set, guard, line })
    }

    fn signed_int(&mut self, label: &str) -> Result<i64, String> {
        let neg = *self.peek() == Tok::Minus;
        if neg {
            self.advance();
        }
        match self.peek().clone() {
            Tok::Int(n) => {
                self.advance();
                Ok(if neg { -n } else { n })
            }
            _ => self.err(label),
        }
    }

    fn example_cells(&mut self, each_ok: bool) -> Result<(Vec<Expr>, Vec<(usize, EachCell)>), String> {
        let mut each = Vec::new();
        if self.each_start() {
            let c = self.each_cell(each_ok)?;
            let cell = Expr { line: c.line, kind: ExprKind::Var(c.var.clone()) };
            each.push((0, c));
            return Ok((vec![cell], each));
        }
        if self.is_kw("any") {
            return Err(format!("error: parse error at line {}: `any` cells are not available yet (lane 042)", self.line()));
        }
        if *self.peek() == Tok::LParen {
            let save = self.pos;
            self.advance();
            let mut cells = Vec::new();
            let mut ok = true;
            if *self.peek() != Tok::RParen {
                loop {
                    if self.is_kw("any") {
                        return Err(format!("error: parse error at line {}: `any` cells are not available yet (lane 042)", self.line()));
                    }
                    if self.each_start() {
                        let c = self.each_cell(each_ok)?;
                        cells.push(Expr { line: c.line, kind: ExprKind::Var(c.var.clone()) });
                        each.push((cells.len() - 1, c));
                    } else {
                        match self.expr() {
                            Ok(e) => cells.push(e),
                            Err(_) => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if *self.peek() == Tok::Comma {
                        self.advance();
                    } else {
                        break;
                    }
                }
            }
            if ok && *self.peek() == Tok::RParen && matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::FatArrow | Tok::Semi)) {
                self.advance();
                return Ok((cells, each));
            }
            if !each.is_empty() {
                return self.err("`)` then `=>` after the cells of an `each` row");
            }
            self.pos = save;
        }
        // A bare name at the head of the row is a cell: `Line => 1;` and `None => false;` end at the row's `=>`.
        let saved_head = std::mem::replace(&mut self.row_cell_head, Some(self.pos));
        let cell = self.expr();
        self.row_cell_head = saved_head;
        Ok((vec![cell?], each))
    }

    /// The token after `pub` starts a type declaration (`struct`, `unique`, `resource`, `enum`).
    fn next_is_type_decl(&self) -> bool {
        matches!(
            self.toks.get(self.pos + 1).map(|t| &t.tok),
            Some(Tok::Ident(s)) if s == "struct" || s == "unique" || s == "resource" || s == "enum"
        )
    }

    /// `static NAME: T = literal;` or `static mut NAME: T = literal;` (R-SND-7).
    fn static_def(&mut self) -> Result<StaticDef, String> {
        let line = self.line();
        self.expect_kw("static")?;
        let mutable = self.eat_kw("mut");
        let name = self.ident("static name")?;
        self.expect(Tok::Colon, "`:`")?;
        let ty = self.ty()?;
        self.expect(Tok::Eq, "`=`")?;
        // A `-` is part of a number literal here (a negative Int or Float); it is folded into the value.
        let neg = *self.peek() == Tok::Minus && matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Int(_)) | Some(Tok::Float(_)));
        if neg {
            self.advance();
        }
        let value = match self.peek().clone() {
            Tok::Str(s) if !neg => {
                self.advance();
                Lit::Str(s)
            }
            Tok::Int(n) => {
                self.advance();
                Lit::Int(if neg { -n } else { n })
            }
            Tok::Float(x) => {
                self.advance();
                Lit::Float(if neg { -x } else { x })
            }
            Tok::Ident(s) if !neg && (s == "true" || s == "false") => {
                self.advance();
                Lit::Bool(s == "true")
            }
            _ => return self.err("a literal (string, integer, float, true or false)"),
        };
        self.expect(Tok::Semi, "`;`")?;
        Ok(StaticDef { name, mutable, ty, value, line })
    }

    fn expect_kw(&mut self, kw: &str) -> Result<(), String> {
        if self.eat_kw(kw) {
            Ok(())
        } else {
            self.err(&format!("`{}`", kw))
        }
    }

    fn peek_is_lparen_after(&self, n: usize) -> bool {
        matches!(self.toks.get(self.pos + n).map(|t| &t.tok), Some(Tok::LParen))
    }

    /// `struct Name { f: T }`, `unique type Name { ... }` or `resource type Name closes E { ... }`.
    /// Returns the declaration and, for an `on_unwind` clause, its body as a function.
    fn struct_def(&mut self, attrs: Vec<Attr>) -> Result<(StructDef, Option<FnDef>), String> {
        let (unique, resource) = if self.eat_kw("resource") {
            self.expect_kw("type")?;
            (true, true)
        } else if self.eat_kw("unique") {
            self.expect_kw("type")?;
            (true, false)
        } else {
            if !self.eat_kw("struct") {
                return self.err("`struct`, `unique type` or `resource type`");
            }
            (false, false)
        };
        let line = self.line();
        let name = self.ident("type name")?;
        let tparams = self.type_params()?;
        let closes = if resource {
            self.expect_kw("closes")?;
            Some(self.type_ident("close error type")?)
        } else {
            None
        };
        self.expect(Tok::LBrace, "`{`")?;
        let mut fields = Vec::new();
        let mut unwind = None;
        let mut unwind_fn = None;
        while *self.peek() != Tok::RBrace {
            if self.is_kw("on_unwind") && self.peek_is_lparen_after(1) {
                let uline = self.line();
                if !resource {
                    return Err(format!(
                        "error: parse error at line {}: `on_unwind` is only written on a resource type (R-OWN-9)",
                        uline
                    ));
                }
                if unwind.is_some() {
                    return Err(format!("error: parse error at line {}: a second `on_unwind` (R-OWN-9)", uline));
                }
                self.advance();
                self.expect(Tok::LParen, "`(`")?;
                self.expect_kw("self")?;
                self.expect(Tok::RParen, "`)`")?;
                let deadline = if self.eat_kw("deadline") {
                    match self.peek().clone() {
                        Tok::Int(n) => {
                            self.advance();
                            Some(n)
                        }
                        _ => return self.err("an integer deadline (logical steps)"),
                    }
                } else {
                    None
                };
                let body = self.block()?;
                let fn_name = format!("on_unwind[{}]", name);
                let self_ty = Type {
                    name: "unique".to_string(),
                    args: vec![Type { name: name.clone(), args: Vec::new(), source: None, region: None }],
                    source: None,
                    region: None,
                };
                unwind = Some(Unwind { fn_name: fn_name.clone(), deadline, line: uline });
                unwind_fn = Some(FnDef {
                    name: fn_name,
                    pkg: String::new(),
                    read_default: self.read_default,
                    tparams: Vec::new(),
                    is_pub: false,
                    idempotent: false,
                    nocancel: false,
                    params: vec![Param { name: "self".to_string(), ty: self_ty, read: false }],
                    ret: None,
                    infer_ret: false,
                    effects: None,
                    body,
                    attrs: Vec::new(),
                    bodyless: false,
                impl_method: false,
                    line: uline,
                });
                if *self.peek() == Tok::Comma {
                    self.advance();
                }
                continue;
            }
            let f = self.ident("field name")?;
            self.expect(Tok::Colon, "`:`")?;
            fields.push((f, self.ty()?));
            if *self.peek() == Tok::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(Tok::RBrace, "`}`")?;
        // Lane 315 D1: a foreign handle (`@foreign` on a `resource type`) written with empty braces gets the `on_unwind` the
        // compiler writes: `discard self.close();`, and the `close()` of a handle calls its C closer once. A handle with a field
        // or an `on_unwind` written is left as written; the checker refuses it (E0707).
        let mut synth_unwind = false;
        if resource && attrs.iter().any(|a| a.name == "foreign") && fields.is_empty() && unwind.is_none() {
            let body = parse_at("fn f() { discard self.close(); }\n", line)?.fns.remove(0).body;
            let fn_name = format!("on_unwind[{}]", name);
            let self_ty = Type {
                name: "unique".to_string(),
                args: vec![Type { name: name.clone(), args: Vec::new(), source: None, region: None }],
                source: None,
                region: None,
            };
            unwind = Some(Unwind { fn_name: fn_name.clone(), deadline: None, line });
            synth_unwind = true;
            unwind_fn = Some(FnDef {
                name: fn_name,
                pkg: String::new(),
                read_default: self.read_default,
                tparams: Vec::new(),
                is_pub: false,
                idempotent: false,
                nocancel: false,
                params: vec![Param { name: "self".to_string(), ty: self_ty, read: false }],
                ret: None,
                infer_ret: false,
                effects: None,
                body,
                attrs: Vec::new(),
                bodyless: false,
                impl_method: false,
                line,
            });
        }
        let def = StructDef { tparams, name, unique, resource, closes, fields, line, unwind, attrs, synth_unwind };
        Ok((def, unwind_fn))
    }

    /// `enum Name { V(T, U), W }` or `unique enum Name { .. }` (lane 299).
    /// The name of the enum at the cursor (`[unique] enum Name`), for an error message written before it is parsed.
    fn enum_name_ahead(&self) -> String {
        let at = if self.is_kw("unique") { self.pos + 2 } else { self.pos + 1 };
        match self.toks.get(at).map(|t| &t.tok) {
            Some(Tok::Ident(n)) => n.clone(),
            _ => "?".to_string(),
        }
    }

    fn enum_def(&mut self) -> Result<EnumDef, String> {
        let line = self.line();
        let unique = self.eat_kw("unique");
        self.eat_kw("enum");
        let name = self.ident("enum name")?;
        let tparams = self.type_params()?;
        self.expect(Tok::LBrace, "`{`")?;
        let mut variants = Vec::new();
        while *self.peek() != Tok::RBrace {
            let v = self.ident("variant name")?;
            let mut payload = Vec::new();
            if *self.peek() == Tok::LParen {
                self.advance();
                if *self.peek() != Tok::RParen {
                    loop {
                        payload.push(self.ty()?);
                        if *self.peek() == Tok::Comma {
                            self.advance();
                        } else {
                            break;
                        }
                    }
                }
                self.expect(Tok::RParen, "`)`")?;
            }
            variants.push((v, payload));
            if *self.peek() == Tok::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(Tok::RBrace, "`}`")?;
        Ok(EnumDef { borrowed_port: false, tparams, name, unique, variants, line })
    }

    /// `impl Error for X { key: literal, ... }` (R-RES-1) or `impl Convert[A, B] for A { }` (R-RES-3).
    fn impl_def(&mut self) -> Result<ImplItem, String> {
        let line = self.line();
        self.eat_kw("impl");
        if self.is_kw("Convert") {
            self.advance();
            self.expect(Tok::LBracket, "`[`")?;
            let from = self.type_ident("source error type")?;
            self.expect(Tok::Comma, "`,`")?;
            let to = self.type_ident("target error type")?;
            self.expect(Tok::RBracket, "`]`")?;
            if !self.eat_kw("for") {
                return self.err("`for`");
            }
            let for_ty = self.type_ident("type name")?;
            if for_ty != from {
                return self.err("the source type of `Convert` after `for`");
            }
            self.expect(Tok::LBrace, "`{`")?;
            let mut method = None;
            if self.is_kw("fn") {
                let mline = self.line();
                self.advance();
                if !self.eat_kw("convert") {
                    return self.err("`convert` (the only method of `Convert`)");
                }
                self.expect(Tok::LParen, "`(`")?;
                // The receiver is `self` or `own self` (R-RES-3: `self` in mode `own`; lane 322, fix round 322b, ruling
                // 117.69), as for any other impl. No other receiver word.
                let first = self.pos;
                let own = self.is_kw("own") && matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Ident(n)) if n == "self");
                if own {
                    self.advance();
                }
                let self_at = self.pos;
                self.expect_kw("self")?;
                self.expect(Tok::RParen, "`)`")?;
                self.expect(Tok::Colon, "`:`")?;
                let ret_first = self.pos;
                let ret = self.ty()?;
                if ret.name != to || !ret.args.is_empty() {
                    return self.err(&format!("the target type `{}` as the return type of `convert`", to));
                }
                let ret_site = RetSite {
                    ty: ret.clone(),
                    line: self.toks[ret_first].line,
                    start: self.toks[ret_first].start,
                    end: self.toks[self.pos - 1].end,
                    mode: None,
                    inner_at: self.toks[ret_first].start,
                };
                let base = Type { name: from.clone(), args: Vec::new(), source: None, region: None };
                let recv_ty = if own { Type { name: "own".to_string(), args: vec![base], source: None, region: None } } else { base };
                let body = self.block()?;
                self.sites.push(SigSite {
                    name: format!("convert[{},{}]", from, to),
                    line: mline,
                    tparams: Vec::new(),
                    self_ty: Some(from.clone()),
                    impl_trait: Some("Convert".to_string()),
                    sig_only: false,
                    registry: false,
                    params: vec![ParamSite {
                        name: "self".to_string(),
                        ty: recv_ty.clone(),
                        line: self.toks[first].line,
                        receiver: true,
                        start: self.toks[first].start,
                        name_at: self.toks[self_at].start,
                        end: self.toks[self_at].end,
                        prefix: None,
                        mode: (first != self_at).then(|| self.word(first)),
                        source: None,
                        inner_at: self.toks[self_at].start,
                    }],
                    ret: Some(ret_site),
                });
                method = Some(FnDef {
                    name: format!("convert[{},{}]", from, to),
                    pkg: String::new(),
                    read_default: self.read_default,
                    tparams: Vec::new(),
                    is_pub: false,
                    idempotent: false,
                    nocancel: false,
                    params: vec![Param { name: "self".to_string(), ty: recv_ty, read: false }],
                    ret: Some(ret),
                    infer_ret: false,
                    // Pure: a conversion runs inside `?`, where no effect is written.
                    effects: Some(Vec::new()),
                    body,
                    attrs: Vec::new(),
                    bodyless: false,
                impl_method: false,
                    line: mline,
                });
            }
            self.expect(Tok::RBrace, "`}`")?;
            let has_method = method.is_some();
            return Ok(ImplItem::Convert(ConvertImpl { from, to, line, has_method }, method));
        }
        if !self.is_kw("Error") {
            return self.trait_impl(line);
        }
        self.advance();
        if !self.eat_kw("for") {
            return self.err("`for`");
        }
        let type_name = self.type_ident("type name")?;
        self.expect(Tok::LBrace, "`{`")?;
        let mut fields = Vec::new();
        while *self.peek() != Tok::RBrace {
            let key = self.ident("field name")?;
            self.expect(Tok::Colon, "`:`")?;
            let value = match self.peek().clone() {
                Tok::Str(s) => {
                    self.advance();
                    Lit::Str(s)
                }
                Tok::Int(n) => {
                    self.advance();
                    Lit::Int(n)
                }
                Tok::Ident(s) if s == "true" || s == "false" => {
                    self.advance();
                    Lit::Bool(s == "true")
                }
                _ => return self.err("a literal (string, integer, true or false)"),
            };
            fields.push((key, value));
            if *self.peek() == Tok::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.expect(Tok::RBrace, "`}`")?;
        Ok(ImplItem::Error(ErrorImpl { type_name, line, fields }))
    }

    fn fn_def(&mut self) -> Result<FnDef, String> {
        let attrs = self.attrs()?;
        if self.self_ty.is_some() && attrs.iter().any(|a| a.name != "pure") {
            return Err(format!("error[E0707]: a method accepts only `@pure` at line {}", attrs[0].line));
        }
        self.fn_def_attrs(attrs)
    }

    /// A function item after its attributes (lane 221; `attrs` is empty for most functions).
    fn fn_def_attrs(&mut self, attrs: Vec<Attr>) -> Result<FnDef, String> {
        let mut pure = attrs.iter().filter(|a| a.name == "pure");
        if let Some(a) = pure.next() {
            if !a.args.is_empty() || pure.next().is_some() {
                return Err(format!("error[E0707]: write `@pure` once without arguments at line {}", a.line));
            }
        }
        let mut is_pub = false;
        let mut idempotent = false;
        let mut nocancel = false;
        loop {
            if self.eat_kw("pub") {
                is_pub = true;
            } else if self.eat_kw("idempotent") {
                idempotent = true;
            } else if self.eat_kw("nocancel") {
                nocancel = true;
            } else {
                break;
            }
        }
        let line = self.line();
        if !self.eat_kw("fn") {
            return self.err("`fn`");
        }
        let name = self.ident("a name after `fn`")?;
        let tparams = self.type_params()?;
        self.tparams_in_scope = tparams.iter().map(|t: &TypeParam| t.name.clone()).collect();
        self.expect(Tok::LParen, "`(`")?;
        let mut params = Vec::new();
        let mut param_sites = Vec::new();
        if *self.peek() != Tok::RParen {
            loop {
                let first = self.pos;
                // The receiver of a trait or impl method: `self`, `borrow self`, `unique self`, `own self` or `var self`
                // (R-TRT-1, D2; a trait may declare `var self` too, so an impl can match it). Only `self` followed by `)` or `,` is a receiver; `self: T` stays an ordinary parameter name.
                let closes = |t: Option<&Token>| matches!(t.map(|t| &t.tok), Some(Tok::RParen) | Some(Tok::Comma));
                let mode_word = match self.peek() {
                    Tok::Ident(s)
                        if self.self_ty.is_some()
                            && matches!(s.as_str(), "borrow" | "unique" | "own" | "var")
                            && matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Ident(n)) if n == "self")
                            && closes(self.toks.get(self.pos + 2)) =>
                    {
                        Some(s.clone())
                    }
                    _ => None,
                };
                let mode = if self.self_ty.is_some() && self.is_kw("self") && closes(self.toks.get(self.pos + 1)) {
                    Some(None)
                } else if let Some(word) = mode_word {
                    self.advance();
                    Some(Some(word))
                } else {
                    None
                };
                if let Some(mode) = mode {
                    let sname = self.self_ty.clone().unwrap_or_default();
                    let self_at = self.pos;
                    self.expect_kw("self")?;
                    let base = Type { name: sname, args: Vec::new(), source: None, region: None };
                    let ty = match mode {
                        None => base,
                        Some(m) => Type { name: m, args: vec![base], source: None, region: None },
                    };
                    param_sites.push(ParamSite {
                        name: "self".to_string(),
                        ty: ty.clone(),
                        line: self.toks[first].line,
                        receiver: true,
                        start: self.toks[first].start,
                        name_at: self.toks[self_at].start,
                        end: self.toks[self_at].end,
                        prefix: None,
                        mode: (first != self_at).then(|| self.word(first)),
                        source: None,
                        inner_at: self.toks[self_at].start,
                    });
                    params.push(Param { name: "self".to_string(), ty, read: false });
                    if *self.peek() == Tok::Comma {
                        self.advance();
                        continue;
                    }
                    break;
                }
                // `own x: T` takes the value (D2, D3); `var x: T` is the prefix form of `x: var T` (R-VAR-3).
                let wrap = if self.own_prefix() {
                    self.advance();
                    Some("own")
                } else if self.is_kw("var") && matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Ident(_))) {
                    self.advance();
                    Some("var")
                } else {
                    None
                };
                let pname_at = self.pos;
                let pname = self.ident("a name")?;
                self.expect(Tok::Colon, "`:`")?;
                // The mode word of the type, read before the type (lane 119, `fix --modes`).
                let type_mode = self.mode_at(wrap.is_none());
                let inner_at = self.toks[type_mode.as_ref().map_or(self.pos, |m| m.2)].start;
                // `var T` is a call-scoped mutable borrow (R-VAR-3); it is written only in a parameter.
                let ty = if let Some(w) = wrap {
                    let inner = self.ty()?;
                    Type { name: w.to_string(), args: vec![inner], source: None, region: None }
                } else if self.eat_kw("var") {
                    let inner = self.ty()?;
                    Type { name: "var".to_string(), args: vec![inner], source: None, region: None }
                } else {
                    self.ty()?
                };
                param_sites.push(ParamSite {
                    name: pname.clone(),
                    ty: ty.clone(),
                    line: self.toks[first].line,
                    receiver: false,
                    start: self.toks[first].start,
                    name_at: self.toks[pname_at].start,
                    end: self.toks[self.pos - 1].end,
                    prefix: wrap.map(|_| self.word(first)),
                    mode: type_mode.as_ref().map(|m| m.0.clone()),
                    source: type_mode.and_then(|m| m.1),
                    inner_at,
                });
                params.push(Param { name: pname, ty, read: false });
                if *self.peek() == Tok::Comma {
                    self.advance();
                } else {
                    break;
                }
            }
        }
        self.expect(Tok::RParen, "`)`")?;
        let ret_site = if *self.peek() == Tok::Colon {
            self.advance();
            Some(self.ret_site()?)
        } else {
            None
        };
        let ret = ret_site.as_ref().map(|r| r.ty.clone());
        let effects = if self.eat_kw("with") {
            let mut effs = vec![self.effect_name()?];
            while *self.peek() == Tok::Comma {
                self.advance();
                effs.push(self.effect_name()?);
            }
            Some(effs)
        } else {
            None
        };
        let mut bodyless = false;
        let (body, infer_ret) = if self.sig_only {
            // A trait method is a signature: `fn m(self): T;`.
            self.expect(Tok::Semi, "`;` (a trait method is a signature)")?;
            (Block { stmts: Vec::new(), tail: None }, false)
        } else if *self.peek() == Tok::Semi && attrs.iter().any(|a| matches!(a.name.as_str(), "wire_root" | "wire_test")) {
            self.advance();
            bodyless = true;
            (Block { stmts: vec![], tail: None }, false)
        } else if *self.peek() == Tok::Semi && attrs.iter().any(|a| a.name == "foreign") {
            // Lane 221 (DECISIONS 116.183 D1, D7; docs/design/FFI_DESIGN.md section 9): `;` in place of the body of a
            // `@foreign` function means no stand-in. The C backend calls the symbol; the interpreter and the simulator stop
            // here: a `__unit` record of kind "foreign" (main.rs prints its text) and `exit(1)`, a run-time stop with no E-code.
            self.advance();
            bodyless = true;
            (foreign_stop_body(&name, line), false)
        } else if *self.peek() == Tok::Eq && matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Ident(s)) if s == "todo") {
            // `fn f(...) = todo;` type-checks and stops with "not implemented" when called (103.33).
            self.advance();
            self.advance();
            self.expect(Tok::Semi, "`;`")?;
            let call = |name: &str, args: Vec<Expr>| Stmt::Expr(Expr { line, kind: ExprKind::Call { name: name.to_string(), args, inst: inst_site() } });
            let msg = Expr { line, kind: ExprKind::Str(format!("not implemented: {}", name)) };
            let code = Expr { line, kind: ExprKind::Int(70, int_site()) };
            let stop = Expr { line, kind: ExprKind::Call { name: "exit".to_string(), args: vec![code], inst: inst_site() } };
            // lane 144 R3: the typed unit record `("todo", message)` (`__unit`, no trace text)
            let kind = |s: &str| Expr { line, kind: ExprKind::Str(s.to_string()) };
            let at = Expr { line, kind: ExprKind::Int(line as i64, int_site()) };
            (Block { stmts: vec![call("__unit", vec![kind("todo"), msg, kind("todo"), at])], tail: Some(Box::new(stop)) }, false)
        } else if *self.peek() == Tok::Eq {
            // `fn f(x: Int) = expr;`: the body is one expression (the equation form). The return type may be left out.
            self.advance();
            let e = self.expr()?;
            self.expect(Tok::Semi, "`;` after the expression of `fn f(...) = ...`")?;
            (Block { stmts: Vec::new(), tail: Some(Box::new(e)) }, ret.is_none())
        } else {
            (self.block()?, false)
        };
        self.tparams_in_scope.clear();
        self.sites.push(SigSite {
            name: name.clone(),
            line,
            tparams: tparams.iter().map(|t| t.name.clone()).collect(),
            self_ty: self.self_ty.clone(),
            impl_trait: self.impl_trait.clone(),
            sig_only: self.sig_only,
            registry: false,
            params: param_sites,
            ret: ret_site,
        });
        Ok(FnDef { name, pkg: String::new(), read_default: self.read_default, tparams, is_pub, idempotent, nocancel, params, ret, infer_ret, effects, body, attrs, bodyless, impl_method: false, line })
    }

    /// An effect in a `with` clause: a name, or a name with one bracketed name (`Foreign[Zlib]`, lane 221), kept as written.
    fn effect_name(&mut self) -> Result<String, String> {
        let name = self.ident("effect name")?;
        if *self.peek() == Tok::LBracket {
            self.advance();
            let arg = self.ident("a library name inside `[ ]`")?;
            self.expect(Tok::RBracket, "`]`")?;
            return Ok(format!("{}[{}]", name, arg));
        }
        Ok(name)
    }

    /// Whether the `[` at the cursor closes with a `]` that is followed by `(` (lane 459): then the bracket holds the type arguments of
    /// a call. The scan counts brackets only and stops at the end of the tokens; it reads nothing.
    fn bracket_follower(&self) -> Option<usize> {
        // A list of type arguments is short; a bracket that is not closed within this many tokens is an index (and the scan stays linear
        // on a hostile `a[a[a[...]]]`).
        const SCAN_LIMIT: usize = 512;
        #[cfg(test)]
        scan_record_call();
        let mut depth = 0usize;
        let mut i = self.pos;
        while let Some(t) = self.toks.get(i).filter(|_| i - self.pos < SCAN_LIMIT) {
            #[cfg(test)]
            scan_record_step();
            match t.tok {
                Tok::LBracket => depth += 1,
                Tok::RBracket => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i + 1);
                    }
                }
                Tok::Semi | Tok::LBrace | Tok::RBrace => return None,
                _ => {}
            }
            i += 1;
        }
        None
    }

    fn ty(&mut self) -> Result<Type, String> {
        self.enter()?;
        let r = self.ty_inner();
        self.depth -= 1;
        r
    }

    fn ty_inner(&mut self) -> Result<Type, String> {
        if self.eat_kw("idempotent") {
            if !self.eat_kw("fn") {
                return self.err("`fn(...)` after `idempotent`");
            }
            let mut t = self.fn_ty()?;
            t.source = Some(match t.source {
                Some(prev) => format!("#idempotent|{}", prev),
                None => "#idempotent".to_string(),
            });
            return Ok(t);
        }
        if self.eat_kw("fn") {
            return self.fn_ty();
        }
        // `dyn Shape`: a trait object of a sealed trait (lane 035 S3, R-TRT-9). The mode goes outside: `unique dyn T`.
        if self.eat_kw("dyn") {
            let inner = self.ty()?;
            return Ok(Type { name: "dyn".to_string(), args: vec![inner], source: None, region: None });
        }
        // Tuple types are deferred (DECISIONS 116.162): a `(` here names the struct form as the fix.
        if *self.peek() == Tok::LParen {
            return self.err::<Type>("type name").map_err(|e| format!("{}\nhelp: {}", e, STRUCT_FORM_FIX));
        }
        let mut name = self.type_ident("type name")?;
        // `Self` in an impl is the implementing type (lane 035 S1); in a trait declaration it stays `Self`.
        if name == "Self" {
            if let Some(me) = self.self_ty.as_ref().filter(|m| *m != "Self") {
                name = me.clone();
            }
        }
        if name == "unique" || name == "borrow" {
            // Mode marker: `unique T`, `borrow T`, or `borrow[p] T` naming the source parameter.
            let source = if *self.peek() == Tok::LBracket {
                self.advance();
                let s = self.ident("source parameter name")?;
                self.expect(Tok::RBracket, "`]`")?;
                Some(s)
            } else {
                None
            };
            let inner = self.ty()?;
            return Ok(Type { name, args: vec![inner], source, region: None });
        }
        let args = self.type_args()?;
        let region = if *self.peek() == Tok::At {
            self.advance();
            // `T@a` names the arena; a bare `T@` (in a struct field) means the holder's arena.
            match self.peek().clone() {
                Tok::Ident(a) if !KEYWORDS.contains(&a.as_str()) => {
                    self.advance();
                    Some(a)
                }
                _ => Some(String::new()),
            }
        } else {
            None
        };
        Ok(Type { name, args, source: None, region })
    }

    fn is_fn_type_effect_next(&self) -> bool {
        if *self.peek() != Tok::Comma {
            return false;
        }
        let Some(t1) = self.toks.get(self.pos + 1).map(|t| &t.tok) else {
            return false;
        };
        if matches!(t1, Tok::RParen | Tok::RBracket | Tok::Eq | Tok::LBrace) {
            return false;
        }
        let Tok::Ident(s) = t1 else {
            return false;
        };
        let t2 = self.toks.get(self.pos + 2).map(|t| &t.tok);
        let t3 = self.toks.get(self.pos + 3).map(|t| &t.tok);
        if matches!(s.as_str(), "own" | "var") && matches!(t2, Some(Tok::Ident(_))) && matches!(t3, Some(Tok::Colon)) {
            return false;
        }
        if matches!(t2, Some(Tok::Colon)) {
            return false;
        }
        const KNOWN_EFFS: &[&str] = &["Net", "Disk", "Clock", "Rand", "Suspend", "Spawn"];
        KNOWN_EFFS.contains(&s.as_str())
            || (s == "Foreign" && matches!(t2, Some(Tok::LBracket)))
            || self.tparams_in_scope.iter().any(|tp| tp == s)
    }

    fn fn_ty(&mut self) -> Result<Type, String> {
        self.expect(Tok::LParen, "`(`")?;
        let mut args = Vec::new();
        if *self.peek() != Tok::RParen {
            loop {
                let pty = if self.own_prefix() {
                    self.advance();
                    let inner = self.ty()?;
                    Type { name: "own".to_string(), args: vec![inner], source: None, region: None }
                } else if self.eat_kw("var") {
                    let inner = self.ty()?;
                    Type { name: "var".to_string(), args: vec![inner], source: None, region: None }
                } else {
                    self.ty()?
                };
                args.push(pty);
                if *self.peek() == Tok::Comma {
                    self.advance();
                    if *self.peek() == Tok::RParen {
                        break;
                    }
                } else {
                    break;
                }
            }
        }
        self.expect(Tok::RParen, "`)`")?;
        let ret = if *self.peek() == Tok::Colon {
            self.advance();
            self.ty()?
        } else {
            Type { name: "Unit".to_string(), args: Vec::new(), source: None, region: None }
        };
        args.push(ret);
        let mut effects = Vec::new();
        if self.eat_kw("with") {
            effects.push(self.effect_name()?);
            while self.is_fn_type_effect_next() {
                self.advance();
                effects.push(self.effect_name()?);
            }
        }
        let source = if effects.is_empty() { None } else { Some(format!("with:{}", effects.join(","))) };
        Ok(Type { name: "fn".to_string(), args, source, region: None })
    }

    fn block(&mut self) -> Result<Block, String> {
        self.enter()?;
        let r = self.block_inner();
        self.depth -= 1;
        r
    }

    fn block_inner(&mut self) -> Result<Block, String> {
        self.expect(Tok::LBrace, "`{`")?;
        let mut stmts = Vec::new();
        let mut tail = None;
        loop {
            if *self.peek() == Tok::RBrace {
                self.advance();
                break;
            }
            let line = self.line();
            if self.eat_kw("let") {
                // `let T { a, .. } = x;`: a type name followed by `{` is field destructuring (R-OWN-11).
                let after_ty = self.pos + if self.type_suffix_at(self.pos + 1) { 3 } else { 1 };
                if matches!(self.peek(), Tok::Ident(_)) && matches!(self.toks.get(after_ty).map(|t| &t.tok), Some(Tok::LBrace | Tok::LBracket)) {
                    let ty = self.type_ident("type name")?;
                    let ty = self.applied_name(ty)?;
                    self.expect(Tok::LBrace, "`{`")?;
                    let mut fields = Vec::new();
                    let mut rest = false;
                    while *self.peek() != Tok::RBrace {
                        if *self.peek() == Tok::DotDot {
                            self.advance();
                            rest = true;
                            break;
                        }
                        fields.push(self.ident("field name")?);
                        if *self.peek() == Tok::Comma {
                            self.advance();
                        } else {
                            break;
                        }
                    }
                    self.expect(Tok::RBrace, "`}`")?;
                    self.expect(Tok::Eq, "`=`")?;
                    let value = self.expr()?;
                    self.expect(Tok::Semi, "`;`")?;
                    stmts.push(Stmt::LetFields { ty, fields, rest, value, line });
                    continue;
                }
                if *self.peek() == Tok::LParen {
                    // `let (tx, rx) = channel(n, policy);`
                    self.advance();
                    let tx = self.ident("sender name")?;
                    self.expect(Tok::Comma, "`,`")?;
                    let rx = self.ident("receiver name")?;
                    self.expect(Tok::RParen, "`)`")?;
                    self.expect(Tok::Eq, "`=`")?;
                    let value = self.expr()?;
                    self.expect(Tok::Semi, "`;`")?;
                    stmts.push(Stmt::LetPair { tx, rx, value, line });
                    continue;
                }
                let name = self.ident("binding name")?;
                let ty = if *self.peek() == Tok::Colon {
                    self.advance();
                    Some(self.ty()?)
                } else {
                    None
                };
                self.expect(Tok::Eq, "`=`")?;
                let value = self.expr()?;
                self.expect(Tok::Semi, "`;`")?;
                stmts.push(Stmt::Let { name, ty, value, line });
                continue;
            }
            if self.eat_kw("var") {
                let name = self.ident("variable name")?;
                let ty = if *self.peek() == Tok::Colon {
                    self.advance();
                    Some(self.ty()?)
                } else {
                    None
                };
                self.expect(Tok::Eq, "`=`")?;
                let value = self.expr()?;
                self.expect(Tok::Semi, "`;`")?;
                stmts.push(Stmt::Var { name, ty, value, line });
                continue;
            }
            if self.eat_kw("while") {
                let cond = self.expr()?;
                let prev_loop = self.in_lambda_loop;
                self.in_lambda_loop = true;
                let body = self.block()?;
                self.in_lambda_loop = prev_loop;
                stmts.push(Stmt::While { cond, body, line });
                continue;
            }
            if self.eat_kw("break") {
                if self.in_lambda && !self.in_lambda_loop {
                    return Err(format!(
                        "error: parse error at line {}: `break` cannot be used inside a lambda\nhelp: a lambda returns its last expression; use a loop to stop early",
                        line
                    ));
                }
                self.expect(Tok::Semi, "`;`")?;
                stmts.push(Stmt::Break(line));
                continue;
            }
            if self.eat_kw("continue") {
                if self.in_lambda && !self.in_lambda_loop {
                    return Err(format!(
                        "error: parse error at line {}: `continue` cannot be used inside a lambda\nhelp: a lambda returns its last expression; use a loop to stop early",
                        line
                    ));
                }
                self.expect(Tok::Semi, "`;`")?;
                stmts.push(Stmt::Continue(line));
                continue;
            }
            if self.eat_kw("for") {
                // `for i in a..b { body }` (R-LOP-4) keeps the `for#idx` / `for#hi` `while` lowering when `src` is `a..b`
                // with a single loop variable. Any other iterable `src` or `(i, x)` binding encodes as:
                //   { let __for_src#N = src; while __for_cond#N(__for_src#N) { let x = __for_elem#N(__for_src#N); ... } }
                let (idx_var, elem_var) = if *self.peek() == Tok::LParen {
                    self.advance();
                    let iv = self.ident("index variable")?;
                    self.expect(Tok::Comma, "`,`")?;
                    let ev = self.ident("loop variable")?;
                    self.expect(Tok::RParen, "`)`")?;
                    (Some(iv), ev)
                } else {
                    (None, self.ident("loop variable")?)
                };
                if !self.eat_kw("in") {
                    return Err(format!("error: expected `in` after the loop variable at line {}", line));
                }
                let src = self.expr()?;
                let prev_loop = self.in_lambda_loop;
                self.in_lambda_loop = true;
                let body = self.block()?;
                self.in_lambda_loop = prev_loop;
                let n = self.for_count;
                self.for_count += 1;
                let v = |name: &str| Expr { line, kind: ExprKind::Var(name.to_string()) };
                let range_pair = if idx_var.is_none() {
                    if let ExprKind::Call { name, args, .. } = &src.kind {
                        if name == "__range" && args.len() == 2 {
                            Some((args[0].clone(), args[1].clone()))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some((lo, hi)) = range_pair {
                    let (idx, hid) = (format!("for#idx{}", n), format!("for#hi{}", n));
                    let one = Expr { line, kind: ExprKind::Int(1, int_site()) };
                    let step = Expr {
                        line,
                        kind: ExprKind::Binary { op: BinOp::Add, lhs: Box::new(v(&idx)), rhs: Box::new(one), ty: int_site() },
                    };
                    let test = Expr {
                        line,
                        kind: ExprKind::Binary { op: BinOp::Lt, lhs: Box::new(v(&idx)), rhs: Box::new(v(&hid)), ty: int_site() },
                    };
                    let mut inner = vec![
                        Stmt::Let { name: elem_var, ty: None, value: v(&idx), line },
                        Stmt::SetVar { name: idx.clone(), value: step, line },
                    ];
                    inner.extend(body.stmts);
                    let looped = Stmt::While { cond: test, body: Block { stmts: inner, tail: body.tail }, line };
                    let outer = Block {
                        stmts: vec![
                            Stmt::Var { name: idx.clone(), ty: None, value: lo, line },
                            Stmt::Var { name: hid, ty: None, value: hi, line },
                            looped,
                        ],
                        tail: None,
                    };
                    stmts.push(Stmt::Expr(Expr { line, kind: ExprKind::Block(outer) }));
                } else {
                    let src_name = format!("__for_src#{}", n);
                    let cond = Expr {
                        line,
                        kind: ExprKind::Call { name: format!("__for_cond#{}", n), args: vec![v(&src_name)], inst: inst_site() },
                    };
                    let mut inner = Vec::new();
                    if let Some(ivar) = idx_var {
                        inner.push(Stmt::Let {
                            name: ivar,
                            ty: None,
                            value: Expr {
                                line,
                                kind: ExprKind::Call { name: format!("__for_idx#{}", n), args: vec![v(&src_name)], inst: inst_site() },
                            },
                            line,
                        });
                    }
                    inner.push(Stmt::Let {
                        name: elem_var,
                        ty: None,
                        value: Expr {
                            line,
                            kind: ExprKind::Call { name: format!("__for_elem#{}", n), args: vec![v(&src_name)], inst: inst_site() },
                        },
                        line,
                    });
                    inner.extend(body.stmts);
                    let looped = Stmt::While { cond, body: Block { stmts: inner, tail: body.tail }, line };
                    let outer = Block {
                        stmts: vec![
                            Stmt::Let { name: src_name, ty: None, value: src, line },
                            looped,
                        ],
                        tail: None,
                    };
                    stmts.push(Stmt::Expr(Expr { line, kind: ExprKind::Block(outer) }));
                }
                continue;
            }
            if self.in_test && self.is_kw("check") {
                // `check e;` (R-TST-2) is kept as the call `check#(e)`; testrun.rs lowers it before any checker sees it.
                self.advance();
                let value = self.expr()?;
                self.expect(Tok::Semi, "`;`")?;
                stmts.push(Stmt::Expr(Expr { line, kind: ExprKind::Call { name: "check#".to_string(), args: vec![value], inst: inst_site() } }));
                continue;
            }
            if self.eat_kw("return") {
                if self.in_lambda {
                    return Err(format!(
                        "error: parse error at line {}: `return` cannot be used inside a lambda\nhelp: a lambda returns its last expression; use a loop to stop early",
                        line
                    ));
                }
                let value = self.expr()?;
                self.expect(Tok::Semi, "`;`")?;
                stmts.push(Stmt::Return(value, line));
                continue;
            }
            if self.eat_kw("discard") {
                let value = self.expr()?;
                self.expect(Tok::Semi, "`;`")?;
                stmts.push(Stmt::Discard(value));
                continue;
            }
            if self.is_kw("with")
                && matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Ident(_)))
                && matches!(self.toks.get(self.pos + 2).map(|t| &t.tok), Some(Tok::Eq))
            {
                // `with x = e { b }` (R-OWN-12): a statement or the block's tail; `with` elsewhere is the effect list.
                self.advance();
                let name = self.ident("binding name")?;
                self.expect(Tok::Eq, "`=`")?;
                let value = Box::new(self.expr()?);
                let body = self.block()?;
                let e = Expr { line, kind: ExprKind::With { name, value, body, conv: RefCell::new(None) } };
                if *self.peek() == Tok::RBrace {
                    tail = Some(Box::new(e));
                } else {
                    if *self.peek() == Tok::Semi {
                        self.advance();
                    }
                    stmts.push(Stmt::Expr(e));
                }
                continue;
            }
            let outer_head = self.stmt_head.replace(self.pos);
            let e = self.expr();
            self.stmt_head = outer_head;
            let e = e?;
            if *self.peek() == Tok::Eq {
                // `x = v;` assigns a var (R-VAR-2); `x.a.b = v;` assigns a field (R-OWN-1).
                let (base, path) = match field_path(&e) {
                    Some(bp) => bp,
                    None => {
                        if let Some((base, vec_path, index, path)) = index_path(&e) {
                            self.advance();
                            let value = self.expr()?;
                            self.expect(Tok::Semi, "`;`")?;
                            stmts.push(Stmt::IndexAssign { base, vec_path, index, path, value, line });
                            continue;
                        }
                        return self.err("a variable, a field (`x.f = v`) or an element (`v[i] = e`) on the left of `=`");
                    }
                };
                self.advance();
                let value = self.expr()?;
                self.expect(Tok::Semi, "`;`")?;
                if path.is_empty() {
                    stmts.push(Stmt::SetVar { name: base, value, line });
                } else {
                    stmts.push(Stmt::Assign { base, path, value, line });
                }
                continue;
            }
            if *self.peek() == Tok::Semi {
                self.advance();
                stmts.push(Stmt::Expr(e));
            } else if *self.peek() == Tok::RBrace {
                tail = Some(Box::new(e));
            } else if matches!(e.kind, ExprKind::If { .. } | ExprKind::Block(_) | ExprKind::Arena { .. } | ExprKind::Match { .. } | ExprKind::Select { .. }) {
                stmts.push(Stmt::Expr(e));
            } else {
                return self.err("`;` or `}`");
            }
        }
        // A tail that is not last is impossible here: a tail is only set right before `}`.
        Ok(Block { stmts, tail })
    }

    /// A match pattern (R-MAT-1): `_`, a lowercase name, `Enum::V(binds)`, an unqualified `V(binds)` (R-MAT-5, resolved
    /// against the scrutinee's enum by the checker; `ty` is empty) or `Ok(x)` / `Err(e)` (resolved the same way, P3).
    /// A `match` arm pattern: alternatives joined by `|` (P1), each a literal or any `pattern`.
    fn arm_pattern(&mut self) -> Result<Pat, String> {
        let first = self.arm_atom()?;
        if *self.peek() != Tok::Pipe {
            return Ok(first);
        }
        let mut alts = vec![first];
        while *self.peek() == Tok::Pipe {
            self.advance();
            alts.push(self.arm_atom()?);
        }
        Ok(Pat::Or(alts))
    }

    fn is_adj_larr(&self, at: usize) -> bool {
        matches!(
            (self.toks.get(at), self.toks.get(at + 1)),
            (Some(a), Some(b)) if a.tok == Tok::Lt && b.tok == Tok::Minus && a.end == b.start
        )
    }

    fn select_arm(&mut self) -> Result<SelectArm, String> {
        let line = self.line();
        let kind = match self.peek().clone() {
            Tok::Ident(w) if w == "default" && matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::FatArrow)) => {
                self.advance();
                SelectArmKind::Default
            }
            Tok::Ident(w) if w == "after" && !self.is_adj_larr(self.pos + 1) => {
                self.advance();
                let ms = self.expr()?;
                SelectArmKind::After(ms)
            }
            Tok::Ident(w) if w == "send" && matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::LParen)) => {
                self.advance();
                self.expect(Tok::LParen, "`(`")?;
                let chan = self.expr()?;
                self.expect(Tok::Comma, "`,`")?;
                let val = self.expr()?;
                self.expect(Tok::RParen, "`)`")?;
                SelectArmKind::Send { chan, val }
            }
            Tok::Ident(bind)
                if !KEYWORDS.contains(&bind.as_str())
                    && (bind.starts_with('_') || bind.chars().next().is_some_and(|c| c.is_ascii_lowercase())) =>
            {
                self.advance();
                if !self.is_adj_larr(self.pos) {
                    return self.err("`<-` after select arm binding");
                }
                self.advance();
                self.advance();
                let op = self.ident("`recv` or `ctx_done`")?;
                self.expect(Tok::LParen, "`(`")?;
                let arg = self.expr()?;
                self.expect(Tok::RParen, "`)`")?;
                match op.as_str() {
                    "recv" => SelectArmKind::Recv { bind, chan: arg },
                    "ctx_done" => SelectArmKind::CtxDone { bind, ctx: arg },
                    _ => return self.err("`recv` or `ctx_done` after `<-`"),
                }
            }
            _ => return self.err("select arm (`v <- recv(ch)`, `send(ch, val)`, `e <- ctx_done(ctx)`, `after ms`, or `default`)"),
        };
        self.expect(Tok::FatArrow, "`=>`")?;
        let body = self.expr()?;
        Ok(SelectArm { line, kind, body })
    }

    fn arm_atom(&mut self) -> Result<Pat, String> {
        match self.peek().clone() {
            Tok::Int(n) => {
                self.advance();
                Ok(Pat::Lit(Lit::Int(n), int_site()))
            }
            Tok::Minus if matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Int(_))) => {
                self.advance();
                let Tok::Int(n) = self.advance() else { unreachable!("the next token is an integer") };
                Ok(Pat::Lit(Lit::Int(-n), int_site()))
            }
            Tok::Str(s) => {
                self.advance();
                Ok(Pat::Lit(Lit::Str(s), int_site()))
            }
            Tok::Ident(s) if s == "true" || s == "false" => {
                self.advance();
                Ok(Pat::Lit(Lit::Bool(s == "true"), int_site()))
            }
            Tok::Float(_) => self.err("a pattern (a Float is not matched; compare it with `==` or `<`)"),
            _ => self.pattern(),
        }
    }

    /// The pattern after `is`: `|` is parsed so that `patlower.rs` can refuse an or-pattern here with E1406 (P1).
    fn is_pattern(&mut self) -> Result<Pat, String> {
        let first = self.arm_atom()?;
        if *self.peek() != Tok::Pipe {
            return Ok(first);
        }
        let mut alts = vec![first];
        while *self.peek() == Tok::Pipe {
            self.advance();
            alts.push(self.arm_atom()?);
        }
        Ok(Pat::Or(alts))
    }

    fn pattern(&mut self) -> Result<Pat, String> {
        let name = self.type_ident("a pattern")?;
        if name == "_" {
            return Ok(Pat::Wild);
        }
        let name = self.applied_name(name)?;
        if *self.peek() == Tok::ColonColon {
            self.advance();
            let vname = self.ident("variant name")?;
            return self.variant_pat(name, vname);
        }
        if name.contains('.') || name.chars().next().map_or(false, |c| c.is_uppercase()) {
            // `Ok` and `Err` too (P3): the checker resolves them against the scrutinee type, so a user enum may declare them.
            return self.variant_pat(String::new(), name);
        }
        Ok(Pat::Bind(name))
    }

    /// The payload slots of a variant pattern: `(a, _, Why::NoUnit)`, or none. All plain binders make the flat `Variant`;
    /// any other slot makes `Nest` (P2).
    fn variant_pat(&mut self, ty: String, name: String) -> Result<Pat, String> {
        let mut subs = Vec::new();
        if *self.peek() == Tok::LParen {
            self.advance();
            if *self.peek() != Tok::RParen {
                loop {
                    subs.push(self.slot_pattern()?);
                    if *self.peek() == Tok::Comma {
                        self.advance();
                    } else {
                        break;
                    }
                }
            }
            self.expect(Tok::RParen, "`)`")?;
        }
        if subs.iter().all(|p| matches!(p, Pat::Wild | Pat::Bind(_))) {
            let binds = subs.into_iter().map(|p| if let Pat::Bind(n) = p { n } else { "_".to_string() }).collect();
            return Ok(Pat::Variant { ty, name, binds });
        }
        Ok(Pat::Nest { ty, name, subs })
    }

    /// One payload slot: a full pattern, alternatives included (P2).
    fn slot_pattern(&mut self) -> Result<Pat, String> {
        self.arm_pattern()
    }

    fn expr(&mut self) -> Result<Expr, String> {
        let lhs = self.binary_at(0)?;
        if *self.peek() == Tok::DotDot {
            let line = self.line();
            self.advance();
            let rhs = self.binary_at(0)?;
            return Ok(Expr {
                line,
                kind: ExprKind::Call {
                    name: "__range".to_string(),
                    args: vec![lhs, rhs],
                    inst: inst_site(),
                },
            });
        }
        Ok(lhs)
    }

    /// The binary operators by precedence, lowest first (Rust order, DECISIONS.md 70.5):
    /// `||`, `&&`, the comparisons, `|`, `^`, `&`, `<< >>`, `+ -`, `* / %`; unary `- ! ~` bind tighter
    /// than all of them. All but the comparisons are left-associative; comparisons do not chain.
    fn binary_at(&mut self, level: usize) -> Result<Expr, String> {
        if level == UNARY_LEVEL {
            return self.unary();
        }
        let mut lhs = self.binary_at(level + 1)?;
        if level == COMPARE_LEVEL && self.is_kw("is") {
            // `x is p` / `x is not p`: the right operand is a pattern, and `is` does not chain (R-MAT-6).
            let line = self.line();
            self.advance();
            let negated = self.eat_kw("not");
            let pat = self.is_pattern()?;
            if self.level_op(level).is_some() || self.is_kw("is") {
                return Err(format!(
                    "error: parse error at line {}: `is` does not chain with another comparison or `is`\nhelp: add parentheses, as in `(a is P) && (b < c)`",
                    self.line()
                ));
            }
            return Ok(Expr { line, kind: ExprKind::Is { scrut: Box::new(lhs), pat, negated } });
        }
        let mut chain = 0usize;
        while let Some(op) = self.level_op(level) {
            if op == BinOp::Sub && self.stmt_block_end == Some(self.pos) {
                break;
            }
            chain += 1;
            if chain > MAX_CHAIN {
                return Err(format!("error: parse error at line {}: an operator chain is longer than {} operands", self.line(), MAX_CHAIN));
            }
            let line = self.line();
            self.advance();
            let rhs = self.binary_at(level + 1)?;
            lhs = Expr { line, kind: ExprKind::Binary { op, lhs: Box::new(lhs), rhs: Box::new(rhs), ty: int_site() } };
            if level == COMPARE_LEVEL && (self.level_op(level).is_some() || self.is_kw("is")) {
                return Err(format!(
                    "error: parse error at line {}: comparison operators cannot be chained\nhelp: add parentheses, as in `(a < b) && (b < c)`",
                    self.line()
                ));
            }
        }
        Ok(lhs)
    }

    /// The operator at the next token, if it belongs to precedence `level` (see `binary_at`).
    fn level_op(&self, level: usize) -> Option<BinOp> {
        let t = self.peek();
        match (level, t) {
            (0, Tok::OrOr) => Some(BinOp::Or),
            (1, Tok::AndAnd) => Some(BinOp::And),
            (2, Tok::EqEq) => Some(BinOp::Eq),
            (2, Tok::NotEq) => Some(BinOp::NotEq),
            (2, Tok::Lt) => Some(BinOp::Lt),
            (2, Tok::Le) => Some(BinOp::Le),
            (2, Tok::Gt) => Some(BinOp::Gt),
            (2, Tok::Ge) => Some(BinOp::Ge),
            (3, Tok::Pipe) => Some(BinOp::BitOr),
            (4, Tok::Caret) => Some(BinOp::BitXor),
            (5, Tok::Amp) => Some(BinOp::BitAnd),
            (6, Tok::Shl) => Some(BinOp::Shl),
            (6, Tok::Shr) => Some(BinOp::Shr),
            (7, Tok::Plus) => Some(BinOp::Add),
            (7, Tok::Minus) => Some(BinOp::Sub),
            (8, Tok::Star) => Some(BinOp::Mul),
            (8, Tok::Slash) => Some(BinOp::Div),
            (8, Tok::Percent) => Some(BinOp::Rem),
            _ => None,
        }
    }

    /// Enters one nesting level, or the error that stops a hostile source (lane 068).
    fn enter(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_NEST {
            return Err(format!("error: parse error at line {}: nesting is deeper than {} levels", self.line(), MAX_NEST));
        }
        Ok(())
    }

    fn unary(&mut self) -> Result<Expr, String> {
        if !matches!(self.peek(), Tok::Minus | Tok::Bang | Tok::Tilde) {
            return self.postfix();
        }
        self.enter()?;
        let r = self.unary_inner();
        self.depth -= 1;
        r
    }

    fn unary_inner(&mut self) -> Result<Expr, String> {
        if *self.peek() == Tok::Minus {
            let line = self.line();
            self.advance();
            let inner = self.unary()?;
            return Ok(Expr { line, kind: ExprKind::Neg(Box::new(inner), int_site()) });
        }
        if *self.peek() == Tok::Bang {
            let line = self.line();
            self.advance();
            let inner = self.unary()?;
            return Ok(Expr { line, kind: ExprKind::Not(Box::new(inner)) });
        }
        if *self.peek() == Tok::Tilde {
            let line = self.line();
            self.advance();
            let inner = self.unary()?;
            return Ok(Expr { line, kind: ExprKind::BitNot(Box::new(inner), int_site()) });
        }
        self.postfix()
    }

    fn postfix(&mut self) -> Result<Expr, String> {
        let mut e = self.primary()?;
        loop {
            match self.peek() {
                Tok::Question => {
                    let line = self.line();
                    self.advance();
                    e = Expr { line, kind: ExprKind::Try(Box::new(e), RefCell::new(None)) };
                }
                Tok::Dot => {
                    let line = self.line();
                    self.advance();
                    let name = if matches!(self.peek(), Tok::Ident(s) if s == "select")
                        && self.toks.get(self.pos + 1).is_some_and(|t| t.tok == Tok::LParen)
                    {
                        self.advance();
                        "select".to_string()
                    } else {
                        self.ident("field or method name")?
                    };
                    if *self.peek() == Tok::LParen {
                        let args = self.args()?;
                        e = Expr { line, kind: ExprKind::Method { recv: Box::new(e), name, args, site: trait_site() } };
                    } else {
                        e = Expr { line, kind: ExprKind::Field { base: Box::new(e), name } };
                    }
                }
                Tok::LBracket => {
                    let line = self.line();
                    self.advance();
                    let index = self.expr()?;
                    self.expect(Tok::RBracket, "`]`")?;
                    e = Expr { line, kind: ExprKind::Index { base: Box::new(e), index: Box::new(index) } };
                }
                _ => break,
            }
        }
        Ok(e)
    }

    fn args(&mut self) -> Result<Vec<Expr>, String> {
        self.expect(Tok::LParen, "`(`")?;
        let mut args = Vec::new();
        if *self.peek() != Tok::RParen {
            loop {
                args.push(self.expr()?);
                if *self.peek() == Tok::Comma {
                    self.advance();
                } else {
                    break;
                }
            }
        }
        self.expect(Tok::RParen, "`)`")?;
        Ok(args)
    }

    /// The byte cap after `arena a budget`: an Int literal, a constant name, or a parenthesized constant
    /// expression (R-REG-6). A bare name is read alone, so that `{` starts the block, not a struct literal.
    fn budget_expr(&mut self) -> Result<Expr, String> {
        let line = self.line();
        if let Tok::Ident(w) = self.peek().clone() {
            self.advance();
            return Ok(Expr { line, kind: ExprKind::Var(w) });
        }
        self.unary()
    }

    fn primary(&mut self) -> Result<Expr, String> {
        let start = self.pos;
        self.enter()?;
        let e = self.primary_inner();
        self.depth -= 1;
        let e = e?;
        if self.stmt_head == Some(start) && matches!(e.kind, ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::Select { .. } | ExprKind::Block(_) | ExprKind::Arena { .. }) {
            self.stmt_block_end = Some(self.pos);
        }
        Ok(e)
    }

    fn primary_inner(&mut self) -> Result<Expr, String> {
        let line = self.line();
        if self.each_start() {
            return Err(each_outside(line));
        }
        match self.peek().clone() {
            Tok::Int(n) => {
                self.advance();
                Ok(Expr { line, kind: ExprKind::Int(n, int_site()) })
            }
            Tok::Float(x) => {
                self.advance();
                Ok(Expr { line, kind: ExprKind::Float(x) })
            }
            Tok::Str(s) => {
                self.advance();
                Ok(Expr { line, kind: ExprKind::Str(s) })
            }
            Tok::LParen => {
                if self.paren_then_fat_arrow() {
                    self.advance();
                    let mut params = Vec::new();
                    if *self.peek() != Tok::RParen {
                        loop {
                            let pline = self.line();
                            let mode = if (self.is_kw("own") || self.is_kw("var") || self.is_kw("borrow"))
                                && matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Ident(w)) if !KEYWORDS.contains(&w.as_str()))
                            {
                                let Tok::Ident(m) = self.advance() else { unreachable!() };
                                Some(m)
                            } else {
                                None
                            };
                            let pname = self.ident("lambda parameter name")?;
                            let ty = if *self.peek() == Tok::Colon {
                                self.advance();
                                let t = if self.eat_kw("var") {
                                    let inner = self.ty()?;
                                    Type { name: "var".to_string(), args: vec![inner], source: None, region: None }
                                } else {
                                    self.ty()?
                                };
                                Some(match mode {
                                    Some(m) => Type { name: m, args: vec![t], source: None, region: None },
                                    None => t,
                                })
                            } else {
                                mode.map(|m| Type { name: m, args: Vec::new(), source: None, region: None })
                            };
                            params.push((pname, ty, pline));
                            if *self.peek() == Tok::Comma {
                                self.advance();
                                if *self.peek() == Tok::RParen {
                                    break;
                                }
                            } else {
                                break;
                            }
                        }
                    }
                    self.expect(Tok::RParen, "`)`")?;
                    self.expect(Tok::FatArrow, "`=>`")?;
                    return self.parse_lambda(line, params);
                }
                self.advance();
                let e = self.expr()?;
                self.expect(Tok::RParen, "`)`")?;
                Ok(e)
            }
            Tok::LBrace => {
                let b = self.block()?;
                Ok(Expr { line, kind: ExprKind::Block(b) })
            }
            Tok::LBracket => {
                self.advance();
                let mut elems = Vec::new();
                if *self.peek() != Tok::RBracket {
                    loop {
                        elems.push(self.expr()?);
                        if *self.peek() == Tok::Comma {
                            self.advance();
                        } else {
                            break;
                        }
                    }
                }
                self.expect(Tok::RBracket, "`]`")?;
                Ok(Expr { line, kind: ExprKind::VecLit(elems) })
            }
            Tok::Ident(word) => match word.as_str() {
                "true" | "false" => {
                    self.advance();
                    Ok(Expr { line, kind: ExprKind::Bool(word == "true") })
                }
                "if" => {
                    self.advance();
                    let cond = self.expr()?;
                    let then = self.block()?;
                    let els = if self.eat_kw("else") {
                        if self.is_kw("if") {
                            let inner = self.primary()?;
                            Some(Block { stmts: vec![], tail: Some(Box::new(inner)) })
                        } else {
                            Some(self.block()?)
                        }
                    } else {
                        None
                    };
                    Ok(Expr {
                        line,
                        kind: ExprKind::If { cond: Box::new(cond), then, els },
                    })
                }
                "try" => {
                    self.advance();
                    let b = self.block()?;
                    Ok(Expr { line, kind: ExprKind::TryBlock(b) })
                }
                "match" => {
                    self.advance();
                    let scrut = self.expr()?;
                    self.expect(Tok::LBrace, "`{`")?;
                    let mut arms = Vec::new();
                    while *self.peek() != Tok::RBrace {
                        let aline = self.line();
                        let pat = self.arm_pattern()?;
                        self.expect(Tok::FatArrow, "`=>`")?;
                        let body = self.expr()?;
                        let block_like = matches!(body.kind, ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::Select { .. });
                        arms.push(Arm { pat, body, line: aline });
                        if *self.peek() == Tok::Comma {
                            self.advance();
                        } else if *self.peek() != Tok::RBrace && !block_like {
                            return self.err("`,` or `}` after a match arm");
                        }
                    }
                    self.expect(Tok::RBrace, "`}`")?;
                    Ok(Expr { line, kind: ExprKind::Match { scrut: Box::new(scrut), arms } })
                }
                "select" => {
                    self.advance();
                    self.expect(Tok::LBrace, "`{`")?;
                    let mut arms = Vec::new();
                    while *self.peek() != Tok::RBrace {
                        let arm = self.select_arm()?;
                        let block_like = matches!(arm.body.kind, ExprKind::Block(_) | ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::Select { .. });
                        arms.push(arm);
                        if *self.peek() == Tok::Comma {
                            self.advance();
                        } else if *self.peek() != Tok::RBrace && !block_like {
                            return self.err("`,` or `}` after a select arm");
                        }
                    }
                    self.expect(Tok::RBrace, "`}`")?;
                    Ok(Expr { line, kind: ExprKind::Select { line, arms } })
                }
                "arena" if matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Ident(_)))
                    && matches!(self.toks.get(self.pos + 2).map(|t| &t.tok), Some(Tok::LBrace))
                    || matches!(self.toks.get(self.pos + 2).map(|t| &t.tok), Some(Tok::Ident(w)) if w == "budget") =>
                {
                    self.advance();
                    let name = self.ident("arena name")?;
                    let budget = if matches!(self.peek(), Tok::Ident(w) if w == "budget") {
                        self.advance();
                        Some(Box::new(self.budget_expr()?))
                    } else {
                        None
                    };
                    let block = self.block()?;
                    Ok(Expr { line, kind: ExprKind::Arena { name, budget, block } })
                }
                "decode" if matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::LBracket)) => {
                    self.advance();
                    self.expect(Tok::LBracket, "`[`")?;
                    let target = self.ty()?;
                    self.expect(Tok::RBracket, "`]`")?;
                    let mut args = self.args()?;
                    if args.len() != 1 {
                        return self.err("one argument to `decode`");
                    }
                    let arg = Box::new(args.remove(0));
                    Ok(Expr { line, kind: ExprKind::Decode { target, arg } })
                }
                "spawn" => {
                    self.advance();
                    let name = self.ident("function name after `spawn`")?;
                    let args = self.args()?;
                    Ok(Expr { line, kind: ExprKind::Spawn { name, args } })
                }
                _ if KEYWORDS.contains(&word.as_str()) => self.err("an expression"),
                _ => {
                    // Leave ordinary dotted expressions to postfix parsing and lexical shadowing.
                    let at_row_head = self.row_cell_head == Some(self.pos);
                    let after = |i: usize| self.toks.get(self.pos + i).map(|t| &t.tok);
                    let qualified = self.type_suffix_at(self.pos + 1)
                        && (matches!(after(3), Some(Tok::ColonColon | Tok::LBracket))
                            || matches!((after(3), after(4), after(5)), (Some(Tok::LBrace), Some(Tok::Ident(_)), Some(Tok::Colon)))
                            || matches!((after(3), after(4), after(5)), (Some(Tok::Dot), Some(Tok::Ident(m)), Some(Tok::LParen)) if m == "new_in"));
                    let word = if qualified {
                        self.type_ident("type name")?
                    } else {
                        self.advance();
                        word
                    };
                    if *self.peek() == Tok::FatArrow && !at_row_head && !qualified {
                        self.advance();
                        return self.parse_lambda(line, vec![(word, None, line)]);
                    }
                    let after = if *self.peek() == Tok::LBracket { self.bracket_follower() } else { None };
                    let token = |i: usize| self.toks.get(i).map(|t| &t.tok);
                    let call = matches!(after.and_then(token), Some(Tok::LParen));
                    let applied = after.is_some_and(|i| match token(i) {
                        Some(Tok::ColonColon) => true,
                        Some(Tok::LBrace) => matches!(token(i + 2), Some(Tok::Colon)),
                        Some(Tok::Dot) => matches!(token(i + 1), Some(Tok::Ident(m)) if m == "new_in"),
                        _ => false,
                    });
                    let word = if applied { self.applied_name(word)? } else { word };
                    if *self.peek() == Tok::Dot
                        && matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Ident(m)) if m == "new_in")
                        && matches!(self.toks.get(self.pos + 2).map(|t| &t.tok), Some(Tok::LParen))
                    {
                        // `T.new_in(a, f: e, ...)`: allocation in the arena named `a` (R-REG-1).
                        self.advance();
                        self.advance();
                        self.expect(Tok::LParen, "`(`")?;
                        let region = self.ident("arena name")?;
                        let mut fields = Vec::new();
                        while *self.peek() == Tok::Comma {
                            self.advance();
                            let f = self.ident("field name")?;
                            self.expect(Tok::Colon, "`:`")?;
                            fields.push((f, self.expr()?));
                        }
                        self.expect(Tok::RParen, "`)`")?;
                        return Ok(Expr { line, kind: ExprKind::NewIn { ty: word, region, fields } });
                    }
                    if *self.peek() == Tok::ColonColon {
                        self.advance();
                        let name = self.ident("variant name")?;
                        // `T::m(args)` with `T` a type parameter of this function: a call of a trait method with no receiver (lane 283).
                        if *self.peek() == Tok::LParen && self.tparams_in_scope.contains(&word) {
                            let args = self.args()?;
                            return Ok(Expr { line, kind: ExprKind::StaticCall { ty: word, name, args, site: trait_site() } });
                        }
                        let args = if *self.peek() == Tok::LParen { self.args()? } else { Vec::new() };
                        return Ok(Expr { line, kind: ExprKind::Variant { ty: word, name, args } });
                    }
                    if call {
                        // `f[T1, T2](args)` (lane 459, B-1044, SYNTAX.md S2): the bracket is a comma list of types only when its matching
                        // `]` is followed by `(`; any other `name [` stays an index read.
                        self.advance();
                        let mut types = vec![self.ty()?];
                        while *self.peek() == Tok::Comma {
                            self.advance();
                            types.push(self.ty()?);
                        }
                        self.expect(Tok::RBracket, "`]`")?;
                        for t in types.iter_mut() {
                            mark_explicit_type_arg(t);
                        }
                        let args = self.args()?;
                        let inst: InstSite = Rc::new(RefCell::new(Some(types)));
                        Ok(Expr { line, kind: ExprKind::Call { name: word, args, inst } })
                    } else if *self.peek() == Tok::LParen {
                        let args = self.args()?;
                        Ok(Expr { line, kind: ExprKind::Call { name: word, args, inst: inst_site() } })
                    } else if *self.peek() == Tok::LBrace
                        && matches!(self.toks.get(self.pos + 1).map(|t| &t.tok), Some(Tok::Ident(_)))
                        && matches!(self.toks.get(self.pos + 2).map(|t| &t.tok), Some(Tok::Colon))
                    {
                        // `Name { f: e, ... }`: a struct literal (the `ident :` lookahead keeps `if x {` apart).
                        self.advance();
                        let mut fields = Vec::new();
                        while *self.peek() != Tok::RBrace {
                            let f = self.ident("field name")?;
                            self.expect(Tok::Colon, "`:`")?;
                            fields.push((f, self.expr()?));
                            if *self.peek() == Tok::Comma {
                                self.advance();
                            } else {
                                break;
                            }
                        }
                        self.expect(Tok::RBrace, "`}`")?;
                        Ok(Expr { line, kind: ExprKind::StructLit { name: word, fields } })
                    } else if word == "None" {
                        // The builtin `Option` constructor (lane 116): a call with no arguments, so `None` is never a variable.
                        Ok(Expr { line, kind: ExprKind::Call { name: word, args: Vec::new(), inst: inst_site() } })
                    } else {
                        Ok(Expr { line, kind: ExprKind::Var(word) })
                    }
                }
            },
            _ => self.err("an expression"),
        }
    }

    fn paren_then_fat_arrow(&self) -> bool {
        const SCAN_LIMIT: usize = 512;
        let mut depth = 0usize;
        let mut i = self.pos;
        while let Some(t) = self.toks.get(i).filter(|_| i - self.pos < SCAN_LIMIT) {
            match t.tok {
                Tok::LParen => depth += 1,
                Tok::RParen => {
                    depth -= 1;
                    if depth == 0 {
                        return matches!(self.toks.get(i + 1).map(|t| &t.tok), Some(Tok::FatArrow));
                    }
                }
                Tok::Semi | Tok::LBrace | Tok::RBrace | Tok::Eof => return false,
                _ => {}
            }
            i += 1;
        }
        false
    }

    fn parse_lambda(&mut self, line: usize, params: Vec<(String, Option<Type>, usize)>) -> Result<Expr, String> {
        let id = format!("{}#{}", line, self.lam_count);
        self.lam_count += 1;
        let prev_lambda = self.in_lambda;
        let prev_loop = self.in_lambda_loop;
        self.in_lambda = true;
        self.in_lambda_loop = false;
        let body = if *self.peek() == Tok::LBrace {
            let bline = self.line();
            let b = self.block()?;
            Expr { line: bline, kind: ExprKind::Block(b) }
        } else {
            self.expr()?
        };
        self.in_lambda = prev_lambda;
        self.in_lambda_loop = prev_loop;
        let stmts = params
            .into_iter()
            .enumerate()
            .map(|(i, (pname, pty, pline))| Stmt::Let {
                name: pname,
                ty: pty,
                value: Expr {
                    line: pline,
                    kind: ExprKind::Call { name: format!("__lam_param#{}", i), args: Vec::new(), inst: inst_site() },
                },
                line: pline,
            })
            .collect();
        Ok(Expr {
            line,
            kind: ExprKind::Call {
                name: format!("__lam#{}", id),
                args: vec![Expr {
                    line,
                    kind: ExprKind::Block(Block { stmts, tail: Some(Box::new(body)) }),
                }],
                inst: inst_site(),
            },
        })
    }
}

/// `x.a.b` as its variable and field names; `None` for any other expression.
pub fn field_path(e: &Expr) -> Option<(String, Vec<String>)> {
    match &e.kind {
        ExprKind::Var(v) => Some((v.clone(), Vec::new())),
        ExprKind::Field { base, name } => {
            let (v, mut path) = field_path(base)?;
            path.push(name.clone());
            Some((v, path))
        }
        _ => None,
    }
}

/// `v[i]`, `v[i].f.g`, `s.slots[i]`, `s.a.slots[i].f`: the base var, the field path to the Vec, the index, and the
/// field path inside the element (Vec stage A / B-992). `None` otherwise.
fn index_path(e: &Expr) -> Option<(String, Vec<String>, Expr, Vec<String>)> {
    match &e.kind {
        ExprKind::Field { base, name } => {
            let (v, vec_path, index, mut path) = index_path(base)?;
            path.push(name.clone());
            Some((v, vec_path, index, path))
        }
        ExprKind::Index { base, index } => {
            let (v, vec_path) = field_path(base)?;
            Some((v, vec_path, (**index).clone(), Vec::new()))
        }
        _ => None,
    }
}

// Lane 549 (test only): what `bracket_then_call` did on this thread, so a test can count scan steps and read no clock. Compiled out of every
// non-test build; the thread-local is per thread, so a test that parses on its own thread reads its own record.
#[cfg(test)]
thread_local! {
    /// (calls, total steps over all calls, most steps in one call, steps of the call in progress).
    static SCAN_RECORD: std::cell::Cell<(usize, usize, usize, usize)> = const { std::cell::Cell::new((0, 0, 0, 0)) };
}

/// Lane 549 (test only): a scan started.
#[cfg(test)]
fn scan_record_call() {
    SCAN_RECORD.with(|r| {
        let (c, t, m, _) = r.get();
        r.set((c + 1, t, m, 0));
    });
}

/// Lane 549 (test only): the scan examined one more token.
#[cfg(test)]
fn scan_record_step() {
    SCAN_RECORD.with(|r| {
        let (c, t, m, cur) = r.get();
        r.set((c, t + 1, m.max(cur + 1), cur + 1));
    });
}

/// Lane 549 (test only): clear this thread's record.
#[cfg(test)]
pub(crate) fn scan_record_reset() {
    SCAN_RECORD.with(|r| r.set((0, 0, 0, 0)));
}

/// Lane 549 (test only): `(calls, total_steps, max_steps_in_one_call)` of `bracket_then_call` on this thread since the last reset.
#[cfg(test)]
pub(crate) fn scan_record_read() -> (usize, usize, usize) {
    SCAN_RECORD.with(|r| {
        let (c, t, m, _) = r.get();
        (c, t, m)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_effects_result_try_and_spawn() {
        let src = r#"
            pub fn fetch(addr: Str): Result[Str, Int] with Net {
                let body = net_call(addr)?;
                body
            }
            fn helper(ch: Channel[Int]) {
                let t = spawn worker(ch);
                recv(ch)
            }
        "#;
        let prog = parse(src).unwrap();
        assert_eq!(prog.fns.len(), 2);

        let fetch = &prog.fns[0];
        assert!(fetch.is_pub);
        assert_eq!(fetch.name, "fetch");
        assert_eq!(fetch.effects, Some(vec!["Net".to_string()]));
        assert_eq!(fetch.ret.as_ref().unwrap().name, "Result");
        assert_eq!(fetch.ret.as_ref().unwrap().args.len(), 2);
        assert_eq!(fetch.line, 2);
        assert!(matches!(
            &fetch.body.stmts[0],
            Stmt::Let { value: Expr { kind: ExprKind::Try(..), .. }, .. }
        ));
        assert!(fetch.body.tail.is_some());

        let helper = &prog.fns[1];
        assert!(!helper.is_pub);
        assert_eq!(helper.effects, None);
        assert!(matches!(
            &helper.body.stmts[0],
            Stmt::Let { value: Expr { kind: ExprKind::Spawn { .. }, .. }, .. }
        ));
    }

    #[test]
    fn rejects_the_hostile_nesting_and_chain_shapes_of_lane_068() {
        // Each shape overflowed the stack of the compiler before the depth guards (lane 068, finding S1-1).
        // A test thread has 2 MB; the compiler runs on a 1 GB stack (main.rs COMPILER_STACK_BYTES), so the check uses a large one too.
        std::thread::Builder::new().stack_size(256 << 20).spawn(hostile_shapes_body).unwrap().join().unwrap();
    }

    fn hostile_shapes_body() {
        let n = 20_000;
        let shapes = [
            format!("fn main() {{ let x = {}1; }}", "-".repeat(n)),
            format!("fn main() {{ let x = {}1{}; }}", "(".repeat(n), ")".repeat(n)),
            format!("fn main() {{ {}{} }}", "if true { ".repeat(n), "} ".repeat(n)),
            format!("fn main() {{ let x: {}Int{} = 1; }}", "Vec[".repeat(n), "]".repeat(n)),
        ];
        for src in &shapes {
            let err = parse(src).unwrap_err();
            assert!(err.contains("nesting is deeper than"), "{}", &err[..err.len().min(200)]);
        }
        let chain = format!("fn main() {{ let x = 1 {}; }}", "+ 1 ".repeat(n));
        assert!(parse(&chain).unwrap_err().contains("operator chain is longer than"));
        // the limits leave room for real code
        let ok = format!("fn main() {{ let x = 1 {}; }}", "+ 1 ".repeat(300));
        assert!(parse(&ok).is_ok());
    }

    #[test]
    fn rejects_missing_semicolon() {
        let err = parse("fn f() { let x = 1 let y = 2; y }").unwrap_err();
        assert!(err.contains("parse error at line 1"), "{}", err);
    }

    #[test]
    fn precedence_binds_mul_tighter_than_add() {
        let prog = parse("fn f(): Int { 1 + 2 * 3 }").unwrap();
        let tail = prog.fns[0].body.tail.clone().unwrap();
        match tail.kind {
            ExprKind::Binary { op: BinOp::Add, rhs, .. } => {
                assert!(matches!(rhs.kind, ExprKind::Binary { op: BinOp::Mul, .. }));
            }
            other => panic!("unexpected tree: {:?}", other),
        }
    }

    fn tail_of(src: &str) -> ExprKind {
        parse(src).unwrap().fns[0].body.tail.clone().unwrap().kind
    }

    #[test]
    fn bit_and_binds_tighter_than_comparison() {
        // Rust order (DECISIONS.md 70.5): `x & 1 == 1` is `(x & 1) == 1`.
        match tail_of("fn f(x: Int): Bool { x & 1 == 1 }") {
            ExprKind::Binary { op: BinOp::Eq, lhs, .. } => {
                assert!(matches!(lhs.kind, ExprKind::Binary { op: BinOp::BitAnd, .. }));
            }
            other => panic!("unexpected tree: {:?}", other),
        }
    }

    #[test]
    fn bit_levels_are_rust_order() {
        // `|` is lowest of the bit operators, then `^`, then `&`, then the shifts.
        match tail_of("fn f(): Int { 1 | 2 ^ 3 & 4 << 5 }") {
            ExprKind::Binary { op: BinOp::BitOr, rhs, .. } => match rhs.kind {
                ExprKind::Binary { op: BinOp::BitXor, rhs, .. } => match rhs.kind {
                    ExprKind::Binary { op: BinOp::BitAnd, rhs, .. } => {
                        assert!(matches!(rhs.kind, ExprKind::Binary { op: BinOp::Shl, .. }));
                    }
                    other => panic!("unexpected tree: {:?}", other),
                },
                other => panic!("unexpected tree: {:?}", other),
            },
            other => panic!("unexpected tree: {:?}", other),
        }
    }

    #[test]
    fn shift_binds_looser_than_addition() {
        match tail_of("fn f(): Int { 1 << 2 + 1 }") {
            ExprKind::Binary { op: BinOp::Shl, rhs, .. } => {
                assert!(matches!(rhs.kind, ExprKind::Binary { op: BinOp::Add, .. }));
            }
            other => panic!("unexpected tree: {:?}", other),
        }
    }

    #[test]
    fn and_binds_tighter_than_or() {
        match tail_of("fn f(): Bool { true || false && false }") {
            ExprKind::Binary { op: BinOp::Or, rhs, .. } => {
                assert!(matches!(rhs.kind, ExprKind::Binary { op: BinOp::And, .. }));
            }
            other => panic!("unexpected tree: {:?}", other),
        }
    }

    #[test]
    fn comparison_does_not_chain() {
        for src in ["fn f(): Bool { 1 < 2 < 3 }", "fn f(): Bool { 1 == 1 == true }", "fn f(): Bool { 1 < 2 != true }"] {
            let err = parse(src).unwrap_err();
            assert!(err.contains("comparison operators cannot be chained"), "{}", err);
            assert!(err.contains("help: add parentheses"), "{}", err);
            assert!(err.contains("line 1"), "{}", err);
        }
    }

    #[test]
    fn parenthesized_comparisons_parse() {
        assert!(parse("fn f(a: Int): Bool { (a < 2) == (2 < a) }").is_ok());
        assert!(parse("fn f(a: Int): Bool { 0 < a && a < 2 }").is_ok());
    }

    #[test]
    fn parses_error_impl_with_its_fields() {
        let prog = parse(
            "impl Error for ParseError { code: \"E_PARSE\", retryable: false, personal: false }\nfn f(): Int { 1 }",
        )
        .unwrap();
        assert_eq!(prog.impls.len(), 1);
        let imp = &prog.impls[0];
        assert_eq!(imp.type_name, "ParseError");
        assert_eq!(imp.line, 1);
        assert_eq!(imp.fields[0], ("code".to_string(), Lit::Str("E_PARSE".to_string())));
        assert_eq!(imp.fields[1], ("retryable".to_string(), Lit::Bool(false)));
        assert_eq!(prog.fns.len(), 1);
    }

    #[test]
    fn rejects_impl_of_a_trait_other_than_error() {
        assert!(parse("impl Convert for X { code: 1 }").is_err());
    }

    // ----- Hole closers (TRACE_MATRIX.md, H7): one small parse per AST variant that no unit test names -----

    fn stmts_of(src: &str) -> Vec<Stmt> {
        parse(src).expect("the snippet parses").fns.remove(0).body.stmts
    }

    /// The value of `let v = <e>;` inside a function body.
    fn let_value(e: &str) -> ExprKind {
        match stmts_of(&format!("fn f() {{\n    let v = {};\n}}\n", e)).remove(0) {
            Stmt::Let { value, .. } => value.kind,
            _ => panic!("expected a let statement for `{}`", e),
        }
    }

    #[test]
    fn ast_expr_int_literal() {
        assert!(matches!(let_value("42"), ExprKind::Int(42, _)));
    }

    #[test]
    fn ast_expr_str_literal() {
        assert!(matches!(let_value("\"hi\""), ExprKind::Str(s) if s == "hi"));
    }

    #[test]
    fn ast_expr_bool_literal() {
        assert!(matches!(let_value("false"), ExprKind::Bool(false)));
    }

    #[test]
    fn ast_expr_var_reference() {
        assert!(matches!(let_value("count"), ExprKind::Var(n) if n == "count"));
    }

    #[test]
    fn ast_expr_call_with_arguments() {
        assert!(matches!(let_value("add(1, 2)"), ExprKind::Call { name, args, .. } if name == "add" && args.len() == 2));
    }

    #[test]
    fn ast_expr_neg_prefix() {
        assert!(matches!(let_value("-1"), ExprKind::Neg(_, _)));
    }

    #[test]
    fn ast_expr_not_prefix() {
        assert!(matches!(let_value("!true"), ExprKind::Not(_)));
    }

    #[test]
    fn ast_expr_bit_not_prefix() {
        assert!(matches!(let_value("~1"), ExprKind::BitNot(_, _)));
    }

    #[test]
    fn ast_expr_block_value() {
        assert!(matches!(let_value("{ 1 }"), ExprKind::Block(_)));
    }

    #[test]
    fn ast_expr_if_with_else() {
        assert!(matches!(let_value("if true { 1 } else { 2 }"), ExprKind::If { els: Some(_), .. }));
    }

    #[test]
    fn ast_with_block_is_a_statement_or_a_tail() {
        // R-OWN-12: `with x = e { b }` at a statement start or as the tail; `with` elsewhere stays the effect list keyword.
        let s = stmts_of("pub fn main() { with f = open()? { print(1); } with g = h { 2 }; }");
        assert!(matches!(&s[0], Stmt::Expr(Expr { kind: ExprKind::With { name, .. }, .. }) if name == "f"));
        assert!(matches!(&s[1], Stmt::Expr(Expr { kind: ExprKind::With { name, .. }, .. }) if name == "g"));
        assert!(matches!(tail_of("pub fn main() { with f = open()? { Ok(1) } }"), ExprKind::With { .. }));
        assert!(parse("pub fn main() { let with = 3; }").is_err());
        assert!(parse("pub fn main() { let x = with f = g { 1 }; }").is_err());
    }

    #[test]
    fn ast_expr_try_block() {
        assert!(matches!(let_value("try { 1 }"), ExprKind::TryBlock(_)));
    }

    #[test]
    fn ast_expr_struct_literal() {
        assert!(matches!(let_value("Point { x: 1, y: 2 }"), ExprKind::StructLit { name, fields } if name == "Point" && fields.len() == 2));
    }

    #[test]
    fn ast_expr_field_access() {
        assert!(matches!(let_value("p.x"), ExprKind::Field { name, .. } if name == "x"));
    }

    #[test]
    fn ast_expr_arena_with_budget() {
        assert!(matches!(let_value("arena a budget 8 { print(1); }"), ExprKind::Arena { name, budget: Some(_), .. } if name == "a"));
    }

    #[test]
    fn ast_expr_new_in_arena() {
        assert!(matches!(let_value("Node.new_in(a, x: 1)"), ExprKind::NewIn { ty, region, fields } if ty == "Node" && region == "a" && fields.len() == 1));
    }

    #[test]
    fn ast_expr_decode_of_a_type() {
        assert!(matches!(let_value("decode[Int](b)"), ExprKind::Decode { .. }));
    }

    #[test]
    fn ast_expr_method_call() {
        assert!(matches!(let_value("v.len()"), ExprKind::Method { name, args, .. } if name == "len" && args.is_empty()));
    }

    #[test]
    fn ast_expr_unit_variant() {
        assert!(matches!(let_value("Color::Red"), ExprKind::Variant { ty, name, args } if ty == "Color" && name == "Red" && args.is_empty()));
    }

    #[test]
    fn ast_expr_variant_with_payload() {
        assert!(matches!(let_value("Shape::Circle(1)"), ExprKind::Variant { args, .. } if args.len() == 1));
    }

    #[test]
    fn ast_expr_match_with_wildcard_arm() {
        assert!(matches!(let_value("match c { Color::Red => 1, _ => 2 }"), ExprKind::Match { arms, .. } if arms.len() == 2));
    }

    #[test]
    fn ast_stmt_expression_statement() {
        assert!(matches!(stmts_of("fn f() {\n    g();\n}\n").remove(0), Stmt::Expr(Expr { kind: ExprKind::Call { .. }, .. })));
    }

    #[test]
    fn ast_stmt_discard() {
        assert!(matches!(stmts_of("fn f() {\n    discard g();\n}\n").remove(0), Stmt::Discard(_)));
    }

    #[test]
    fn ast_stmt_return_with_value() {
        assert!(matches!(stmts_of("fn f(): Int {\n    return 1;\n}\n").remove(0), Stmt::Return(_, _)));
    }

    #[test]
    fn ast_stmt_var_declaration() {
        assert!(matches!(stmts_of("fn f() {\n    var n = 1;\n}\n").remove(0), Stmt::Var { name, .. } if name == "n"));
    }

    #[test]
    fn ast_stmt_set_var_of_a_local() {
        let s = stmts_of("fn f() {\n    var n = 1;\n    n = 2;\n}\n");
        assert!(matches!(&s[1], Stmt::SetVar { name, .. } if name == "n"));
    }

    #[test]
    fn ast_stmt_assign_to_a_field_path() {
        let s = stmts_of("fn f() {\n    var p = Point { x: 1, y: 2 };\n    p.x = 3;\n}\n");
        assert!(matches!(&s[1], Stmt::Assign { base, path, .. } if base == "p" && path == &vec!["x".to_string()]));
    }

    #[test]
    fn ast_stmt_let_pair_of_a_channel() {
        assert!(matches!(stmts_of("fn f() {\n    let (tx, rx) = channel(1, Block);\n}\n").remove(0), Stmt::LetPair { tx, rx, .. } if tx == "tx" && rx == "rx"));
    }

    #[test]
    fn ast_stmt_let_fields_with_rest() {
        let s = stmts_of("fn f(p: Pipe) {\n    let Pipe { a, .. } = p;\n}\n");
        assert!(matches!(&s[0], Stmt::LetFields { ty, fields, rest: true, .. } if ty == "Pipe" && fields.len() == 1));
    }

    #[test]
    fn ast_stmt_while_loop_with_break_and_continue() {
        let s = stmts_of("fn f() {\n    while true {\n        continue;\n        break;\n    }\n}\n");
        match &s[0] {
            Stmt::While { body, .. } => {
                assert!(matches!(body.stmts[0], Stmt::Continue(_)));
                assert!(matches!(body.stmts[1], Stmt::Break(_)));
            }
            _ => panic!("expected a while statement"),
        }
    }

    #[test]
    fn ast_stmt_break_in_a_loop() {
        let s = stmts_of("fn f() {\n    while true {\n        break;\n    }\n}\n");
        match &s[0] {
            Stmt::While { body, .. } => assert!(matches!(body.stmts[0], Stmt::Break(_))),
            _ => panic!("expected a while statement"),
        }
    }

    #[test]
    fn ast_stmt_continue_in_a_loop() {
        let s = stmts_of("fn f() {\n    while true {\n        continue;\n    }\n}\n");
        match &s[0] {
            Stmt::While { body, .. } => assert!(matches!(body.stmts[0], Stmt::Continue(_))),
            _ => panic!("expected a while statement"),
        }
    }

    /// The chars of `src` from `a` to `b` (lane 119, `fix --modes`).
    fn span(src: &str, a: usize, b: usize) -> String {
        src.chars().skip(a).take(b - a).collect()
    }

    /// The text of a word, checked against its span.
    fn word_text(src: &str, w: &Option<Word>) -> Option<String> {
        w.as_ref().map(|w| {
            assert_eq!(span(src, w.start, w.end), w.text);
            w.text.clone()
        })
    }

    #[test]
    fn parse_sites_records_the_words_and_spans_of_each_parameter() {
        let src = "fn f(a: borrow Bytes, var b: Int, c: var Int, own d: Bytes, e: unique Bytes): unique Bytes { 1 }\n";
        let (prog, sites) = parse_sites(src).unwrap();
        assert_eq!(prog, parse(src).unwrap());
        assert_eq!(sites.len(), 1);
        let f = &sites[0];
        assert_eq!((f.name.as_str(), f.line, f.registry, f.self_ty.clone()), ("f", 1, false, None));
        let got: Vec<(String, String, Option<String>, Option<String>, String)> = f
            .params
            .iter()
            .map(|p| {
                assert_eq!(span(src, p.name_at, p.name_at + p.name.len()), p.name);
                (
                    span(src, p.start, p.end),
                    p.name.clone(),
                    word_text(src, &p.prefix),
                    word_text(src, &p.mode),
                    span(src, p.inner_at, p.end),
                )
            })
            .collect();
        let s = |x: &str| x.to_string();
        assert_eq!(
            got,
            vec![
                (s("a: borrow Bytes"), s("a"), None, Some(s("borrow")), s("Bytes")),
                (s("var b: Int"), s("b"), Some(s("var")), None, s("Int")),
                (s("c: var Int"), s("c"), None, Some(s("var")), s("Int")),
                (s("own d: Bytes"), s("d"), Some(s("own")), None, s("Bytes")),
                (s("e: unique Bytes"), s("e"), None, Some(s("unique")), s("Bytes")),
            ]
        );
        let ret = f.ret.as_ref().unwrap();
        assert_eq!(
            (ret.line, span(src, ret.start, ret.end), word_text(src, &ret.mode), span(src, ret.inner_at, ret.end)),
            (1, s("unique Bytes"), Some(s("unique")), s("Bytes"))
        );
    }

    #[test]
    fn parse_sites_records_receivers_and_the_trait_of_an_impl() {
        let src = "trait T {\n    fn m(borrow self): Int;\n}\nimpl T for S {\n    fn m(own self): Int { 1 }\n}\n";
        let (prog, sites) = parse_sites(src).unwrap();
        assert_eq!(prog.trait_impls.len(), 1);
        assert_eq!(sites.len(), 2);
        let (decl, imp) = (&sites[0], &sites[1]);
        assert_eq!((decl.line, decl.self_ty.as_deref(), decl.impl_trait.as_deref(), decl.sig_only), (2, Some("Self"), None, true));
        assert_eq!((imp.line, imp.self_ty.as_deref(), imp.impl_trait.as_deref(), imp.sig_only), (5, Some("S"), Some("T"), false));
        let r = &decl.params[0];
        let s = |x: &str| x.to_string();
        assert_eq!(
            (r.name.as_str(), r.receiver, word_text(src, &r.mode), span(src, r.start, r.end), span(src, r.inner_at, r.end)),
            ("self", true, Some(s("borrow")), s("borrow self"), s("self"))
        );
        let r = &imp.params[0];
        assert_eq!((word_text(src, &r.mode), span(src, r.name_at, r.name_at + 4)), (Some(s("own")), s("self")));
    }

    #[test]
    fn parse_sites_records_the_own_receiver_of_a_convert_impl() {
        // Lane 322, fix round 322b (ruling 117.69): `own self` is the receiver of a Convert method, as of any other impl.
        let src = "// modes: new\nimpl Convert[A, B] for A {\n    fn convert(own self): B { B { a: self } }\n}\n";
        let (prog, sites) = parse_sites(src).unwrap();
        assert_eq!((prog.converts.len(), prog.converts[0].has_method, prog.fns.len()), (1, true, 1));
        let f = &prog.fns[0];
        assert_eq!((f.name.as_str(), f.line, f.read_default), ("convert[A,B]", 3, true));
        let s = |x: &str| x.to_string();
        assert_eq!((f.params[0].name.as_str(), f.params[0].ty.clone()), ("self", Type { name: s("own"), args: vec![Type { name: s("A"), args: Vec::new(), source: None, region: None }], source: None, region: None }));
        assert_eq!(sites.len(), 1);
        let c = &sites[0];
        assert_eq!((c.name.as_str(), c.line, c.self_ty.as_deref(), c.impl_trait.as_deref(), c.sig_only, c.registry), ("convert[A,B]", 3, Some("A"), Some("Convert"), false, false));
        let r = &c.params[0];
        assert_eq!(
            (r.name.as_str(), r.receiver, word_text(src, &r.mode), word_text(src, &r.prefix), span(src, r.start, r.end), span(src, r.inner_at, r.end)),
            ("self", true, Some(s("own")), None, s("own self"), s("self"))
        );
        let ret = c.ret.as_ref().unwrap();
        assert_eq!((ret.line, span(src, ret.start, ret.end), word_text(src, &ret.mode)), (3, s("B"), None));
        // A plain `self` records no mode word; a Convert impl takes no other receiver word.
        let plain = "impl Convert[A, B] for A {\n    fn convert(self): B { B { a: self } }\n}\n";
        let (prog, sites) = parse_sites(plain).unwrap();
        assert_eq!((prog.fns[0].params[0].ty.name.as_str(), word_text(plain, &sites[0].params[0].mode)), ("A", None));
        for word in ["borrow", "unique", "var"] {
            assert!(parse(&format!("impl Convert[A, B] for A {{ fn convert({} self): B {{ B {{ a: 1 }} }} }}", word)).is_err(), "{}", word);
        }
    }

    #[test]
    fn parse_sites_records_the_function_type_of_a_registry() {
        let src = "registry R: Registry[Int, fn(borrow Req, unique Bytes, own Bytes): Int] { 1 => g };\n";
        let (prog, sites) = parse_sites(src).unwrap();
        assert_eq!(prog.registries.len(), 1);
        let r = &sites[0];
        assert_eq!((r.name.as_str(), r.line, r.registry, r.self_ty.is_none(), r.params.len()), ("R", 1, true, true, 3));
        let s = |x: &str| x.to_string();
        let got: Vec<(String, String, Option<String>, Option<String>, String)> = r
            .params
            .iter()
            .map(|p| {
                (
                    p.name.clone(),
                    span(src, p.start, p.end),
                    word_text(src, &p.prefix),
                    word_text(src, &p.mode),
                    span(src, p.inner_at, p.end),
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                (s("#1"), s("borrow Req"), None, Some(s("borrow")), s("Req")),
                (s("#2"), s("unique Bytes"), None, Some(s("unique")), s("Bytes")),
                (s("#3"), s("own Bytes"), Some(s("own")), None, s("Bytes")),
            ]
        );
        let ret = r.ret.as_ref().unwrap();
        assert_eq!((span(src, ret.start, ret.end), word_text(src, &ret.mode)), (s("Int"), None));
    }

    #[test]
    fn parse_sites_records_the_source_of_a_borrow_and_the_type_parameters() {
        let src = "fn g[T](p: Bytes, c: borrow[p] T): Int { 1 }\n";
        let (_, sites) = parse_sites(src).unwrap();
        let g = &sites[0];
        assert_eq!(g.tparams, vec!["T".to_string()]);
        assert_eq!(g.params[0].mode, None);
        let c = &g.params[1];
        assert_eq!(
            (c.source.as_deref(), word_text(src, &c.mode), span(src, c.start, c.end), span(src, c.inner_at, c.end)),
            (Some("p"), Some("borrow".to_string()), "c: borrow[p] T".to_string(), "T".to_string())
        );
    }
    // ----- lane 315: attributes before a struct, a resource type and an enum -----

    #[test]
    fn attrs_before_a_struct_are_kept() {
        let p = parse("@repr(c, ctype: \"ldiv_t\")\nstruct LDiv { quot: Int, rem: Int }\n").unwrap();
        let s = &p.structs[0];
        assert!(s.is_repr_c());
        assert_eq!(s.repr_ctype(), Some("ldiv_t"));
        assert!(!s.is_handle());
        assert!(s.unwind.is_none());
    }

    #[test]
    fn a_foreign_handle_gets_a_synthesized_on_unwind() {
        let p = parse("@foreign(lib: Libc, reason: \"r\", closes: h_close)\nresource type H closes E { }\n").unwrap();
        let s = &p.structs[0];
        assert!(s.is_handle() && s.synth_unwind && s.fields.is_empty());
        assert_eq!((s.foreign_closer(), s.foreign_lib()), (Some("h_close"), Some("Libc")));
        let u = s.unwind.as_ref().unwrap();
        assert_eq!(u.fn_name, "on_unwind[H]");
        let f = p.fns.iter().find(|f| f.name == u.fn_name).unwrap();
        assert!(matches!(f.body.stmts.as_slice(), [Stmt::Discard(_)]));
    }

    #[test]
    fn a_handle_with_on_unwind_written_keeps_it_as_written() {
        let p = parse("@foreign(lib: Libc, reason: \"r\", closes: h_close)\nresource type H closes E { on_unwind(self) { discard self.close(); } }\n").unwrap();
        assert!(!p.structs[0].synth_unwind && p.structs[0].unwind.is_some());
    }

    #[test]
    fn an_attribute_before_an_enum_is_refused_by_the_parser() {
        let e = parse("@repr(c)\nenum C { A, B }\n").unwrap_err();
        assert!(e.starts_with("error[E1505]:") && e.contains("`@repr(c)` on the enum `C`"), "{}", e);
        let e = parse("@foreign(lib: X, reason: \"r\")\nunique enum D { A }\n").unwrap_err();
        assert!(e.starts_with("error[E0707]:") && e.contains("`D`"), "{}", e);
    }
    // ----- lane 459 (B-1044): explicit type arguments of a call -----

    /// The first call of `name` in the body of `main`: its type arguments, as the parser seeds them into the site.
    fn call_targs(src: &str, name: &str) -> Option<Vec<String>> {
        let prog = parse(src).unwrap();
        let main = prog.fns.iter().find(|f| f.name == "main").unwrap();
        let mut found = None;
        fn walk(e: &Expr, name: &str, found: &mut Option<Vec<String>>) {
            match &e.kind {
                ExprKind::Call { name: n, args, inst } => {
                    if n == name && found.is_none() {
                        *found = Some(inst.borrow().as_ref().map(|v| v.iter().map(|t| t.name.clone()).collect()).unwrap_or_default());
                    }
                    args.iter().for_each(|a| walk(a, name, found));
                }
                ExprKind::Index { base, index } => {
                    walk(base, name, found);
                    walk(index, name, found);
                }
                _ => {}
            }
        }
        for st in &main.body.stmts {
            if let Stmt::Let { value, .. } = st {
                walk(value, name, &mut found);
            }
            if let Stmt::Expr(e) = st {
                walk(e, name, &mut found);
            }
        }
        found
    }

    #[test]
    fn gen459_b1044_a_call_with_type_arguments_is_a_call_with_those_types() {
        let src = "fn main() { let r = build[Rec](3); }";
        assert_eq!(call_targs(src, "build"), Some(vec!["Rec".to_string()]));
        let src = "fn main() { let r = pair[Int, Str](1, \"a\"); }";
        assert_eq!(call_targs(src, "pair"), Some(vec!["Int".to_string(), "Str".to_string()]));
    }

    #[test]
    fn gen459_b1044_a_call_without_type_arguments_has_an_open_site() {
        assert_eq!(call_targs("fn main() { let r = build(3); }", "build"), Some(Vec::new()));
    }

    #[test]
    fn gen459_b1044_a_nested_type_argument_is_read_with_the_type_parser() {
        let src = "fn main() { let r = build[Result[Int, Str]](3); }";
        assert_eq!(call_targs(src, "build"), Some(vec!["Result".to_string()]));
    }

    #[test]
    fn gen459_b1044_an_index_read_is_not_a_call() {
        for src in ["fn main() { let a = xs[0]; }", "fn main() { let a = xs[i + 1]; }", "fn main() { let a = m[f(x)]; }", "fn main() { let a = xs[i][j]; }", "fn main() { let a = xs[Rec]; }"] {
            let prog = parse(src).unwrap();
            let main = prog.fns.iter().find(|f| f.name == "main").unwrap();
            let Stmt::Let { value, .. } = &main.body.stmts[0] else { panic!("{src}") };
            assert!(matches!(value.kind, ExprKind::Index { .. }), "{src}: {:?}", value.kind);
        }
    }

    #[test]
    fn gen459_b1044_an_index_followed_by_a_call_is_a_parse_error() {
        assert!(parse("fn main() { let a = xs[0](1); }").is_err());
        assert!(parse("fn main() { let a = xs[i + 1](1); }").is_err());
        assert!(parse("fn main() { let a = f[Int](1)(2); }").is_err());
    }

    #[test]
    fn gen459_b1044_an_index_whose_bracket_looks_like_a_type_and_is_called_is_a_call_not_an_index() {
        let prog = parse("fn main() { let a = xs[Rec](1); }").unwrap();
        let main = prog.fns.iter().find(|f| f.name == "main").unwrap();
        let Stmt::Let { value, .. } = &main.body.stmts[0] else { panic!() };
        assert!(matches!(&value.kind, ExprKind::Call { name, .. } if name == "xs"), "{:?}", value.kind);
    }

    #[test]
    fn gen459_b1044_an_empty_or_unclosed_type_argument_list_is_a_parse_error() {
        assert!(parse("fn main() { let a = f[](1); }").is_err());
        assert!(parse("fn main() { let a = f[Int, ](1); }").is_err());
        assert!(parse("fn main() { let a = f[Int(1); }").is_err());
    }

    #[test]
    fn a_bare_name_before_the_arrow_of_an_examples_row_is_a_cell_not_a_lambda() {
        // R-TST-3: a bare unit-variant name at the head of a row (`Line => 1;`, `None => false;`) is the cell, and the
        // `=>` is the row's arrow, never the arrow of a one-parameter lambda.
        let src = "enum Shape { Circle(Int), Line, Dot }\n\
                   fn area(s: Shape): Int { match s { Circle(r) => r, Line => 1, Dot => 7 } }\n\
                   fn is_none(x: Option[Int]): Bool { match x { None => true, Some(_) => false } }\n\
                   examples area { Circle(3) => 3; Line => 1; Dot => 7; Shape::Line => 1; }\n\
                   examples is_none { None => true; None() => true; Some(1) => false; }\n\
                   bench area { Line => 1; }\n";
        let prog = parse(src).unwrap();
        let area = &prog.examples[0];
        assert_eq!(area.rows.len(), 4, "{:?}", area.rows);
        assert!(matches!(&area.rows[1].cells[0].kind, ExprKind::Var(n) if n == "Line"), "{:?}", area.rows[1].cells[0].kind);
        assert!(matches!(&area.rows[1].want, Want::Value(Expr { kind: ExprKind::Int(1, _), .. })), "{:?}", area.rows[1].want);
        assert!(matches!(&area.rows[2].cells[0].kind, ExprKind::Var(n) if n == "Dot"), "{:?}", area.rows[2].cells[0].kind);
        assert!(
            matches!(&area.rows[3].cells[0].kind, ExprKind::Variant { ty, name, args } if ty == "Shape" && name == "Line" && args.is_empty()),
            "{:?}",
            area.rows[3].cells[0].kind
        );
        // A bare `None` is the builtin Option constructor, exactly as `None()`.
        let is_none = &prog.examples[1];
        assert_eq!(is_none.rows.len(), 3, "{:?}", is_none.rows);
        for row in [&is_none.rows[0], &is_none.rows[1]] {
            assert!(
                matches!(&row.cells[0].kind, ExprKind::Call { name, args, .. } if name == "None" && args.is_empty()),
                "{:?}",
                row.cells[0].kind
            );
        }
        assert!(matches!(&is_none.rows[2].cells[0].kind, ExprKind::Call { name, args, .. } if name == "Some" && args.len() == 1));
        // A `bench` row reads the same cells.
        assert!(matches!(&prog.benches[0].rows[0].cells[0].kind, ExprKind::Var(n) if n == "Line"), "{:?}", prog.benches[0].rows[0].cells[0].kind);
    }

    #[test]
    fn a_bare_name_lambda_still_parses_away_from_the_head_of_a_row() {
        let prog = parse("fn main() { let f = x => x + 1; }\n").unwrap();
        let main = prog.fns.iter().find(|f| f.name == "main").unwrap();
        let Stmt::Let { value, .. } = &main.body.stmts[0] else { panic!() };
        assert!(matches!(&value.kind, ExprKind::Call { name, .. } if name.starts_with("__lam#")), "{:?}", value.kind);
        // Inside the arguments of a row cell the arrow is a lambda again.
        let prog = parse("fn apply(n: Int, f: Int): Int { f }\nexamples apply { apply(1, x => x) => 1; }\n").unwrap();
        let row = &prog.examples[0].rows[0];
        let ExprKind::Call { args, .. } = &row.cells[0].kind else { panic!("{:?}", row.cells[0].kind) };
        assert!(matches!(&args[1].kind, ExprKind::Call { name, .. } if name.starts_with("__lam#")), "{:?}", args[1].kind);
    }
}
