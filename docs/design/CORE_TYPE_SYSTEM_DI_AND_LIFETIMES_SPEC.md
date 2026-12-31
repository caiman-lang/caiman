# Core Type System, Compile-Time Dependency Injection, and Object Lifetimes Specification

Status: draft
Area: language-compiler
Covers: prototype/src/types.rs, prototype/src/mono.rs, prototype/src/checker.rs, prototype/src/parser.rs, prototype/src/patlower.rs, prototype/src/pkg.rs, docs/spec/CORE_CALCULUS.md, docs/design/SIMPLICITY_DOCTRINE.md

**Date:** 2026-12-30 (base 31a40ea2a). **Builds on:** [DECISIONS.md](../../DECISIONS.md) (103.4, 103.26, 103.28, 103.54, 116.157, 117.539, 118.64, 118.71), [ARCHITECTURE.md](ARCHITECTURE.md) (G1–G8), [CORE_CALCULUS.md](../spec/CORE_CALCULUS.md), [SIMPLICITY_DOCTRINE.md](SIMPLICITY_DOCTRINE.md), [ARCHITECTURE_RULES_DESIGN.md](ARCHITECTURE_RULES_DESIGN.md), [DDD_CQRS_EVENT_SOURCING_ARCHITECTURE_SPEC.md](DDD_CQRS_EVENT_SOURCING_ARCHITECTURE_SPEC.md). **Supersedes:** none.

> **Design notice (nothing built yet):** User-defined generic data and trait declarations, open vtable `dyn Trait` (`lane 035` S5), `mod_name.TypeName` qualified types (`B-865`), binder-free nested `is` lowering (`B-2310`), `@pure` / `pure_domain = true`, `B-2485` static `EventCodec`/`Upcast` derivation, `std/wire`, and `@wire` compile-time dependency injection are proposed designs; nothing in them is built on `main` yet. Every statement about today's compiler is grounded in `prototype/src/{parser,resolve,patlower,checker,types,mono,pkg,cgen}.rs`, [ERROR_CODES.md](../spec/ERROR_CODES.md), and `tools/layers/complexity_counts.tsv`. Unmeasured latency and cycle figures are labelled `judgement (unverified), credence X%` per [DECISIONS.md](../../DECISIONS.md) 87.2; all C benchmarks run `"C via gcc -O2"` ([DECISIONS.md](../../DECISIONS.md) 62.3, 73.1, 118.65).

## Glossary for the owner

- **Monomorphization:** Generating one concrete, specialized C struct and C function per distinct type argument list at compile time (for example, `Page[Order]` becomes `S_Page__Order`), eliminating runtime boxing and generic pointer indirection.
- **Vtable (virtual method table) & fat pointer:** A two-word (`16`-byte) value `{ data_ptr, vtable_ptr }` pairing an instance pointer with a read-only static table of function pointers so cross-package code can call a trait interface without knowing the concrete struct at compile time.
- **Object safety:** The compile-time rule ensuring a trait can be called through a `16`-byte `dyn Trait` fat pointer without knowing the concrete type's size or generating infinite vtable slots (no `Self` by value in non-receiver parameters/returns, and no generic type parameters on methods).
- **Closed-world devirtualization:** A compiler optimization in `mono.rs` that replaces an indirect vtable call `repo.save(order)` with a direct, inlineable C call `OrderRepo_save_PgOrderRepo(repo, order)` whenever only one concrete implementation reaches that call site in the compiled binary.
- **Referential transparency (purity):** The mathematical property that a function (`decide`, `evolve`) depends solely on its arguments and produces no observable side effects—not even console `print`, `log`, `arg`, or `exit`—so replaying the same inputs always produces bit-identical outputs.
- **Composition root:** The single top-level startup module (`role = "app"`) that wires concrete adapters (`PgOrderRepo`) into abstract domain ports (`dyn OrderRepo`), keeping business logic free of global state and infrastructure imports.
- **Captive dependency:** A lifetime bug where a long-lived singleton (`app` lifetime) captures a short-lived per-request object (`scoped` or `pooled` lifetime), causing stale request state, memory leaks, or connection-pool starvation; Caiman rejects this at compile time (`E0202`).
- **Singleflight initialization:** Coalescing concurrent cold-start callers of a lazy `app` resource (`OnceCell`) so exactly one riverflow executes the initializer while sibling riverflows suspend cleanly and share the resulting handle (or retry cleanly if initialization returns `Err`).
- **LIFO unwind:** Releasing acquired resources in exact reverse construction order (Last-In, First-Out) on scope exit, early `?` error return, `SIGTERM` shutdown, or riverflow cancellation.

---

## 1. Simplicity Doctrine & Complexity Ratchet Budget (`+0` Keywords, `+0` Error Codes)

Today `tools/layers/complexity_counts.tsv` records `reserved_keywords = 30` (cap `35`), `contextual_words = 13` (cap `10`, frozen debt—must never grow), `directive_words = 1` (`import`), `grammar_productions = 127`, `error_codes = 99` (cap `120`), and `warning_codes = 15` (cap `40`). Every capability in this specification ships with **`+0` new reserved keywords**, **`+0` new contextual words**, **`+0` new error codes** (reusing existing `E0108`, `E0109`, `E0202`, `E0301`, `E0601`, `E0606`, `E0608`, `E0611`, `E0707`, `E1002`, `E1402`, `E1503`, `E1504`), **zero tracing GC**, **zero higher-kinded types (`F[_]`)**, and **zero runtime reflection**.

### 1.1 Feature Admission Table ([SIMPLICITY_DOCTRINE.md](SIMPLICITY_DOCTRINE.md) Section 6)

| Feature | Child Sentence (1–2 lines) | 3-Line `.cm` Example | Boilerplate / Idiom Replaced | Explicit Non-Goals (Cannot Do) | `complexity_ratchet.py` Delta | Removal Plan | Layer (`L0..L4`) |
|---|---|---|---|---|---|---|---|
| **Generic Data & Trait Types** (`struct S[T]`, `enum E[T]`, `resource type R[T]`, `trait Tr[T]`) | A type with `[T]` is a cookie cutter: write the box once, and the compiler stamps out a real box for each type you put inside. | `unique type Page[T] { items: Vec[T], next: Int }`<br>`trait Repo[T] { fn get(borrow self, id: Int): Option[T]; }`<br>`let p = Page[Int] { items: [1, 2], next: 2 };` | Per-type hand-copied container, `Pool`, `Lease`, `OnceCell`, and repository definitions (`vi_`/`mi_` prefix clones; `B-820`, `B-842`). | No higher-kinded `F[_]` (`E0601`), no associated types, no `where` clauses, no specialization, no blanket `impl`s. | `+0` kw, `+0` ctx, `+3` prods (`TypeParams` on `StructDef`/`EnumDef`/`TraitDef`), `+0` E-codes. | Expand `mono.rs` output once via `caiman-proto --emit-mono` to materialize concrete structs. | `L3` (using `Page[Int]`); `L4` (authoring `[T]`). `L0..L2` untouched. |
| **Open Dynamic Dispatch** (`unsealed dyn Trait`, `lane 035` S5) | `dyn Trait` is a two-word plug that holds any adapter from any package keeping that trait's promise. | `trait ClockPort { fn now_ms(borrow self): Int; }`<br>`fn age(c: borrow dyn ClockPort, t0: Int): Int = c.now_ms() - t0;`<br>`let a = age(FakeClock { t: 500 }, 100);` | Monolithic single-package `sealed trait` ports that prevented hexagonal `adapters` packages from implementing `domain` ports. | No downcasting on unsealed `dyn` (no `Any`/RTTI), no `Self` in non-receiver positions (`E0606`), no `Send` without explicit bound (`E0403`). | `+0` kw (`trait`, `dyn` exist), `+0` ctx, `+0` prods, `+0` E-codes (`E0601`/`E0606`/`E0611` exist). | Mark cross-package traits `sealed` inside a merged composition package or pass generic `[R: OrderRepo]` bounds. | `L4` only (`L0..L3` vocabulary untouched). |
| **Pattern & Module Polish** (const/byte `match`, `B-2310`, `B-865` `m.Type`) | `match` tests numbers, bytes, and named constants directly; `m.Name` picks the right type when two imports share a name. | `static OK_CODE: UInt16 = 200;`<br>`fn ok(c: UInt16): Bool = match c { OK_CODE => true, _ => false };`<br>`fn parse_hdr(b: borrow billing.Header): Bool = b.ver is 1;` | Chains of `if x == CONST`, type-renaming workarounds across modules (`B-865`), and workarounds for spurious `E0102`/`E0115` on nested `is` (`B-2310`). | No regex/range guards in `match` arms, no `import ... as` aliasing, no multi-segment `a.b.Type` beyond the single module qualifier `m.Type`. | `+0` kw, `+0` ctx, `+1` prod (`QualType`), `+0` E-codes. | Desugar constant `match` arms to `if`/`==`; rename clashing types across sibling modules. | Literal `match` improves `L2`; `m.Type` & borrow `is` sit in `L4`. |
| **Strict Referential Purity** (`@pure` & `pure_domain = true`) | A `@pure` function is pure math: given the same inputs, it always gives the same answer and never talks to the outside world. | `@pure`<br>`fn evolve(var s: Account, ev: LedgerEv) { s.ver = s.ver + 1; }`<br>`// print("x") or exit(1) inside evolve -> E0301` | Unchecked convention where `print`, `eprint`, `log`, `arg`, or `exit` (`builtin_effects == []`) silently escaped `effects = []` domain checks. | Does not restrict local `var` mutation of owned values or checked arithmetic panic on invariant bug (`R-RES-5`). | `+0` kw, `+0` ctx, `+0` prods (`Attr` exists), `+0` E-codes (`E0301`, `E0707`). | Strip `@pure` attributes and `pure_domain` manifest key; standard `R-EFF-1` checking remains. | `L4` (`L0` `fn main() { print(1); }` stays completely unchanged). |
| **Zero-Overhead `derive` `EventCodec` & `Upcast`** (`B-2485`, `R-DER-6`) | `@schema` and `Upcast` teach the compiler how to read old saved events and turn them into today's shape with zero hand-written byte math. | `@schema(version: 2, event_type: 10)`<br>`derive Encode, Decode for HoldPlacedV2;`<br>`impl Upcast[HoldPlacedV1, HoldPlacedV2] for HoldPlacedV1 { ... }` | Manual big-endian byte-offset codecs and hand-maintained `UPCASTERS` boilerplate across large DDD event catalogs. | No reflection, no dynamic JSON schema discovery, no non-POD `Str`/`Classified` inside `pod_in` domain event ADTs (`E1002`). | `+0` kw, `+0` ctx (`derive` item already in `R-DER-1`), `+1` prod, `+0` E-codes (`E1002`). | Emit the generated `.cm` `encode_*`/`decode_*` functions and `Registry[Int, UpcastFn]` source directly. | `L4` only. |
| **Compile-Time Lifetimes & DI** (`@wire`, `AppScope`, `ReqScope`, `Lazy[T]`, `Lease[T]`) | `@wire` connects your app's building blocks once at compile time and closes every resource backwards when the request or app ends. | `@wire(lifetime: "app")`<br>`fn db_pool(cfg: borrow DbCfg): Result[PgError, PgPool] with Net { ... }`<br>`@wire(lifetime: "scoped", lazy: true)`<br>`fn uow(p: borrow PgPool): Result[PgError, PgUnitOfWork] { ... }` | Hidden mutable singletons, manual `main` startup/rollback pyramids, reflection IoC containers, and forgotten `close()` leaks. | No runtime service locator (`get_service("name")`), no dynamic classpath scanning, no captive `app -> scoped` edges (`E0202`). | `+0` kw, `+0` ctx, `+0` prods (`Attr` exists), `+0` E-codes (`E0202`, `E0707`, `E1503`, `E1504`). | Materialize the generated `AppScope`/`ReqScope` structs and constructor functions via `--emit-wire`. | `L4` (`role = "app"` composition roots). |

---

## 2. Core Type System & Identity Completions (`+0` New Reserved Keywords)

### 2.1 User-Defined Generic Data & Trait Types (`struct Pair[A, B]`, `unique type Page[T]`, `enum Validated[E, T]`, `resource type Lease[T]`, `trait Repo[T]`)

Today `prototype/src/parser.rs` attaches `tparams: Vec<TypeParam>` only to `FnDef` (`line 401`), while `StructDef` (`line 252`), `EnumDef` (`line 322`), `TraitDef` (`line 202`), and `TraitImpl` (`line 211`) are monomorphic. This forces standard library and application authors to duplicate container and DDD infrastructure per concrete type (`B-820`, `B-842`).

#### 2.1.1 Surface Syntax & AST Representation (`parser.rs`)

Square-bracket type parameters `[T: Bound1 + Bound2, U]`—identical to generic function syntax—extend to `struct`, `unique type`, `resource type`, `enum`, `unique enum`, `trait`, and `impl`:

```caiman
// 1. Plain counted generic struct (valid for any counted T; E0109 if instantiated with unique/resource T)
struct CursorPage[T] {
    first: Option[T],
    next_cursor: Int,
    has_more: Bool,
}

// 2. Unique generic container holding Vec[T] (R-OWN-10: a Vec[T] field makes the holder unique)
unique type Page[T] {
    items: Vec[T],
    next_cursor: Int,
}

// 3. Generic algebraic data type (error/validation accumulator, E first like Result[E, T])
unique enum Validated[E, T] {
    Invalid(Vec[E]),
    Valid(T),
}

// 4. Linear generic resource lease (R-OWN-7, R-OWN-9): returned to an app-lifetime Pool[T] on close/unwind
resource type Lease[T] closes PoolErr {
    slot_idx: Int,
    epoch: Int,
    pool_id: Int,
    on_unwind(self) {
        discard pool_release_slot(self.pool_id, self.slot_idx, self.epoch);
    }
}

// 5. Generic Hexagonal Repository Port trait
trait Repo[Id, Agg, E] {
    fn find(borrow self, id: Id): Result[E, Option[Agg]] with Net, Suspend;
    fn save(borrow self, agg: borrow Agg, expected_ver: Int): Result[E, Int] with Net, Suspend;
}
```

AST extensions in `prototype/src/parser.rs`:
- `StructDef` gains `pub tparams: Vec<TypeParam>`.
- `EnumDef` gains `pub tparams: Vec<TypeParam>`.
- `TraitDef` gains `pub tparams: Vec<TypeParam>`.
- `TraitImpl` becomes `{ pub tparams: Vec<TypeParam>, pub trait_name: String, pub trait_args: Vec<Type>, pub for_ty: Type, pub line: usize, pub methods: Vec<String> }`.

#### 2.1.2 Kind, Ownership, and Linear Resource Discipline (`types.rs`)

1. **Kind `*` enforcement (`R-TRT-7`, closing `B-2307`):** Every type parameter in a type, trait, impl, or function declaration has kind `*`. Writing `struct Mapper[F[_], T]` or `fn lift[F[_], T](x: T): F[T]` is rejected uniformly with `E0601` (*"type parameter `F` cannot have higher-kinded parameters `[...]`; Caiman type parameters have kind `*` (R-TRT-7)"*).
2. **Two-phase ownership & linearity checking (`R-OWN-7`–`R-OWN-10`):**
   - **Declaration check (parametric):** `types.rs` checks the generic body treating `Ty::Param("T")` as abstract capabilities constrained only by `T`'s trait bounds (`R-TRT-5`, `E0605`). A `resource type Lease[T] closes E` must declare `E` implementing `Error` (`E0501`) and provide `on_unwind(self)` (`E0805`).
   - **Instantiation check (concrete, post-substitution):** Before `mono.rs` emits an instance `S[A1, A2]`, `types.rs` validates the substituted field/variant graph against `R-OWN-8`, `R-OWN-10`, and `R-VAR-1`:
     - A plain `struct CursorPage[T]` (not `unique type` and not `resource type`) instantiated with a `unique` or `resource` argument (`CursorPage[Bytes]` or `CursorPage[File]`) fails with `E0109` at the instantiation site (*"`CursorPage[Bytes]` is a plain `struct` and cannot hold unique field `first: Option[Bytes]`; declare `unique type` (R-OWN-10)"*).
     - `Page[A]` holding `Vec[A]` validates `pod_elem(A)` (`E0111` if `A` is `Bytes` or a non-POD ADT holding `Str`), closing `B-842`.
     - A `unique type Holder[T]` accepts plain or `unique` `T` (`Bytes`, `Vec[Int]`, `unique type`), and rejects `resource` `T` (`File`, `Lease[PgConn]`) with `E0109` (must be `resource type`).
     - A `resource type` closes its resource fields in declared order on both `close()` and `on_unwind(self)` (`R-OWN-7`, `E0107`).
     - Cyclic counted reachability through `Cell[...]` after type-argument substitution is rejected with `E0108` (`R-OWN-8`), and polymorphic expansion depth is capped at `32` nested type constructors (`E0108` on non-regular infinite expansion such as `Inf[T] -> Inf[Option[T]]`).
   - **Coherence (`R-TRT-2`, `R-TRT-3`):** An `impl[T] Trait[A] for Type[B]` obeys the orphan rule (`E0602`: either `Trait` or the head constructor of `Type` is local to the package) and pairwise unification overlap check (`E0603`: `impl[T] Show for Vec[T]` and `impl Show for Vec[Int]` overlap and fail with `E0603`).

#### 2.1.3 Monomorphization & Mangling in `mono.rs` and `cgen.rs`

`mono.rs` extends its breadth-first instantiation worklist (`VecDeque`) from functions to `(TypeConstructor, Vec<ConcreteType>)` and `(TraitImpl, Vec<ConcreteType>)`:

- **Canonical HIR/MIR mangling (`Type$Arg1_Arg2`):** Consistent with `R$call` and `Trait$dyn` in `mono.rs`, a concrete generic data type `Validated[LedgerErr, AccountState]` materializes in `Program::enums` / `Program::structs` under the deterministic internal name `Validated$LedgerErr_AccountState` (nested arguments encode arity-unambiguously via length-delimited tokens, e.g., `CursorPage[Option[Int]]` -> `CursorPage$1_Option$1_Int`). Generic functions keep `instance_name` (`f[A,B]`), and `cgen.rs` / `cgen_mir.rs` `type_cnames` mangles `$`, `[`, `,`, `]` to ISO C99 `S_Validated__LedgerErr_AccountState` (with a 64-char FNV-1a hash suffix on collision, preserving `B-864` / `DECISIONS.md` 118.75 so no `$` reaches ISO C).
- **Zero duplicate emission:** Identical concrete instantiations across modules in a build share one `StructDef`/`EnumDef` and one C `typedef struct`, reported by `--emit-mono-stats`.

---

### 2.2 Open Dynamic Dispatch (`unsealed dyn Trait`, Completing Core Identity #3 / `lane 035 S5`)

Today `R-TRT-9` ([ERROR_CODES.md](../spec/ERROR_CODES.md) `E0601`) restricts `dyn Trait` to `sealed trait`, which `mono.rs:419` lowers to a closed tag enum `Trait$dyn` whose implementors must all reside in the trait's own package (`R-TRT-10`, `E0608`). While `sealed trait` is ideal for closed in-package ASTs, Hexagonal Architecture requires **open cross-package dispatch**: `<ctx>_ports` (`layer = 4`) defines `trait OrderRepo`, `<ctx>_application` (`layer = 5`) accepts `borrow dyn OrderRepo` or `unique dyn OrderRepo`, `<ctx>_adapters` (`layer = 6`) implements `PgOrderRepo`, and test suites implement `FakeOrderRepo`—without `<ctx>_ports` ever importing Postgres (`E1504`).

#### 2.2.1 Exact C11 Fat-Pointer & Static `.rodata` Vtable ABI

An unsealed `dyn Trait` compiles to a **16-byte two-word struct** (`2 x 8` bytes on 64-bit Tier-1/Tier-2 targets) paired with one immutable `static const` vtable per `(Trait, ConcreteType)` pair in `.rodata`:

```c
/* Generated once per object-safe unsealed trait `OrderRepo` */
typedef struct __cm_vtable_OrderRepo {
    uint64_t type_id;                 /* 64-bit FNV-1a of "<pkg>::<ConcreteType>" (audit/debug only; no user RTTI) */
    uint64_t size;                    /* sizeof(ConcreteType) */
    uint64_t align;                   /* _Alignof(ConcreteType) */
    void (*retain)(void *data);       /* increments refcount for counted `dyn`; NULL for `borrow dyn` & `unique dyn` */
    void (*drop)(void *data);         /* releases refcount or frees `unique` box + inner Bytes/Vec on scope exit/unwind; NULL for `borrow dyn` */
    /* Method slots in exact trait declaration order: */
    cm_Res_RepoErr_Opt_Order (*find)(void *self, int64_t order_id);
    cm_Res_RepoErr_Int       (*save)(void *self, const S_Order *order, int64_t expected_ver);
} __cm_vtable_OrderRepo;

/* 16-byte fat pointer value representation for `borrow dyn OrderRepo`, `dyn OrderRepo`, and `unique dyn OrderRepo` */
typedef struct {
    void *data;
    const __cm_vtable_OrderRepo *vt;
} __cm_dyn_OrderRepo;
```

#### 2.2.2 Mode Preservation, Allocation Cost, and `on_unwind` Destructor Semantics

Coercion from a concrete `T` (`impl Trait for T`) to `[mode] dyn Trait` strictly preserves ownership mode (`R-TRT-9`, `DECISIONS.md` 103.28):

| Surface Type | Permitted Source `T` | Coercion Allocation & `data` Target | Copy / Move Rule | Scope Exit & Riverflow `on_unwind` Cleanup (`G1`, `G7`) |
|---|---|---|---|---|
| **`borrow dyn Trait`** | `borrow T`, plain `T` place, `unique T` place, or `unique dyn Trait` lent in call (`B-651`) | **`0` heap allocs.** `data = (void *)&place` (or `udyn.data` when lending `unique dyn`). `vt = &__cm_vt_Trait_T`. | Second-class (`R-OWN-3`, `R-OWN-5`): valid for the call only; cannot be stored in fields, returned (`E0103`), or put in `Option`/`Vec` (`E0105`). | None (`borrow` owns nothing; `vt->drop` is never called by the callee). |
| **`dyn Trait`** (counted) | Plain counted `struct` or `enum` `T` (`!unique`, `!resource`, no `@a` region) | If `T` is already a heap-counted node, `data = ptr` (`0` extra allocs); if `T` is a by-value plain struct, `1` counted box ([VALUE_LAYOUT.md](VALUE_LAYOUT.md) L1 16 B header + `sizeof(T)`). | Shared value: copy calls `if (d.vt && d.vt->retain) d.vt->retain(d.data)`. Cannot call `unique self` or `var self` methods (`E0101`). | Normal exit, `?`, and cancelled state-machine `fN_drop` call `if (d.data) d.vt->drop(d.data)`. |
| **`unique dyn Trait`** | `unique type` or `unique enum` `T` (holding `Bytes`, `Vec`, or nested `unique` fields; no `@a` region) | `1` single-owner heap box `p = rt_alloc(sizeof(T))` (`0` refcount header, [VALUE_LAYOUT.md](VALUE_LAYOUT.md) L8); `*p = moved_val`; moved source place zeroed (`memset`). | Single owner (`R-OWN-2`): moves on bind/pass/return (`d.data = NULL` on move); lends to `borrow dyn Trait` without moving; allows `borrow self`, `var self`, and `unique self` (`own self`) methods. | Registered in `fx.owned` / `fx.all_owned`: scope exit, `?`, `break`, and riverflow cancellation `fN_drop` run `if (d.data) { d.vt->drop(d.data); d.data = NULL; }`, freeing inner `Bytes`/`Vec`/unique fields and the box (`live_allocs == 0`). |

**Why linear `resource type` (`closes E`) and `@a` arena values cannot coerce to owned `dyn Trait` (`E0601` / `E0202`):**
- An arena value `T@a` coerced to `dyn Trait` could escape its lexical `arena` block (`E0202`, `lane 035e`). Passing `&val_in_a` to a `borrow dyn Trait` parameter remains rejected with `E0202` unless proven non-escaping (`R-REG-2`).
- A linear `resource type X closes E` requires a checked `close(): Result[E, Unit]` (`R-OWN-7`) and shielded `on_unwind(self) [deadline D]` (`R-OWN-9`), whereas `vt->drop` is an infallible void destructor. Therefore, linear OS resources (`PgConn`, `File`, `Lease[T]`) are never erased into owned `unique dyn`; instead, an adapter either holds an `app`-lifetime `PgPool` handle inside a `struct PgOrderRepo` (counted `dyn OrderRepo` or `borrow dyn OrderRepo`) and leases a `PgConn` inside the method, or a `scoped` unit passes a live `PgUnitOfWork` as `borrow dyn OrderRepo` for the duration of the command handler (`0` heap allocs, `R-OWN-7` linear close preserved on the concrete `PgUnitOfWork` in `ReqScope`!).

#### 2.2.3 Object-Safety Rules (`R-TRT-6`, `E0606` / `E0601`) & Stackless `Suspend`

A trait `Tr` is object-safe for `dyn Tr` if and only if every receiver-bearing method satisfies:
1. **Receiver-only `Self`:** The first parameter is `self`, `own self`, `borrow self`, `unique self`, or `var self`, and `Self` does not appear in any other parameter type, return type, or trait argument (`E0606` with fix help: *"method `clone_repo` mentions `Self` in its return type, so `dyn OrderRepo` cannot know the return size; return a fixed type or take a generic `[R: OrderRepo]` parameter instead"*).
2. **No method-level type or effect parameters:** Generic methods `fn map[U](borrow self, ...)` cannot populate a fixed-size static vtable (`E0606`: *"move `[U]` to the trait declaration `trait Mapper[U]`"*).
3. **No `Send` unless declared (`R-SND-3`, `E0403`):** `dyn Tr` is `!Send` across `spawn` and `Channel` unless the trait declares `trait Tr: Send` (requiring every `impl Tr for T` to satisfy `T: Send`, checked at the `impl` site with `E0403`).
4. **Stackless riverflow `Suspend` across `dyn Tr` (`R-RVR-5`, Owner Decision `O1`):** Caiman riverflows compile to explicit stackless state machines (`cgen.rs`). When an unsealed trait method declares `with Suspend` (for example, `fn find(borrow self, id: Int): Result[RepoErr, Option[Order]] with Net, Suspend;`):
   - **Fast path (closed-world link unit):** In any standalone executable or test binary (`!emit_lib`), `mono.rs` knows the finite set of types `T_1..T_k` implementing `Tr` that coerce to `dyn Tr`. If `k == 1`, the call devirtualizes to a direct state-machine call; if `2 <= k <= 8`, `mono.rs` lowers the suspending `dyn` call to a tag/vtable-pointer switch with an inline union state-machine sub-frame (`0` heap frame allocation), identical to `sealed trait` (`E1101` checks recursion across all `T_1..T_k`).
   - **Open-library fallback (`--emit-lib` or `k > 8`):** For each suspending trait method `m`, the vtable carries a frame-constructor/stepper pair `(rt_fhdr *(*m_new)(void *self, Args..., RetSlot *out), size_t frame_bytes)` allocated from the shard's riverflow frame slab (`rt_push_frame`) and checked for cycle-freedom via conservative effect-graph edges (`E1101` if any `impl` can re-enter `Tr::m`).

#### 2.2.4 Closed-World Devirtualization in `mono.rs`

Before emitting C, `mono.rs` builds `coerced_impls[Trait]`: the set of concrete types `T` whose `(Trait, T)` vtable is referenced by at least one live coercion reachable from `main` (or `@export` roots):
- **`|coerced_impls[Trait]| == 1` (single active implementor `{T_0}`):** Every `recv.m(args)` on `dyn Trait` is rewritten to a direct call `Trait::m[T_0](*(T_0 *)recv.data, args)` (passing `recv.data` by pointer for `borrow`/`var` or by move for `own`/`unique`). In both single-adapter production microservices (`PgOrderRepo`) and unit-test binaries (`FakeOrderRepo`), Hexagonal Ports pay **zero indirect-branch cost** and inline under `gcc -O2`.
- **`|coerced_impls[Trait]| > 1`:** Emits `recv.vt->m(recv.data, args)` (one load + one indirect call), recorded in `--audit` (`dynamic dispatch sites`, [LANG_AUDIT.md](../spec/LANG_AUDIT.md)) and `--emit-mono-stats`.

---

### 2.3 Pattern, Module, Strict Purity, and Zero-Overhead Schema Evolution Polish

#### 2.3.1 Literal & Constant `match` Arms and Jump-Table Lowering (`R-MAT-8`, `R-MAT-9`)

Today `parser.rs:519` supports `Pat::Lit(Lit, IntSite)` for raw `Int`, `Float`, `Str`, and `Bool` literals, lowered by `lower.rs` into sequential `if`/`==` chains. Three completions finish ergonomic protocol/HTTP/byte matching:

1. **Fixed-width integer & ASCII byte literals:** `IntSite` unifies integer literal patterns (`0`, `200`, `0x43`, and ASCII byte literal `b'C'` lexed as `UInt8`-compatible integer literal `67`) with any scrutinee width (`Int`, `Int8`..`Int64`, `UInt8`..`UInt64`), reporting `E0505` at compile time if a literal arm lies outside the scrutinee's width range (for example, `256` on a `UInt8` scrutinee) and `E1408` on duplicate values.
2. **Named `static` constants in patterns:** Today an uppercase identifier `HTTP_OK` in `match code { HTTP_OK => ... }` is misparsed as an unqualified enum variant (`Pat::Variant`), failing with `E1412` on an `Int` scrutinee. After `resolve.rs` binds names and before `patlower.rs` runs, a `const_pat` fold rewrites any bare or module-qualified `Pat::Variant` / `Pat::Bind` with 0 payload slots whose resolved target is an immutable `StaticDef` (`static HTTP_OK: Int = 200;`) into `Pat::Lit(static_def.value.clone(), int_site())`.
3. **C `switch` lowering (`cgen.rs` / `cgen_mir.rs`):** When a flat `Match` has an integer scrutinee (`Int` or `Int8`..`UInt64`), `>= 3` `Pat::Lit(Lit::Int(_))` arms, and a trailing `_` arm, the C backend emits a native C99 `switch (scrut) { case 0: ...; case 200: ...; default: ...; }` instead of nested `if`/`else`, enabling `gcc -O2` jump-table and binary-search lowering.

```caiman
static HTTP_OK: Int = 200;
static HTTP_NOT_FOUND: Int = 404;

fn classify_status(code: Int): Str = match code {
    0 => "transport_err",
    HTTP_OK => "ok",
    HTTP_NOT_FOUND => "missing",
    _ => "other",
};
```

#### 2.3.2 Fix for `B-2310` (`RT1-07`) and `B-2299` (`RT1-04`) in `patlower.rs`, `resolve.rs`, and `pkg.rs`

- **Root cause of `B-2310`:** In `prototype/src/patlower.rs:456-474`, `Pass::is_chain` lowers `r is Err(OuterErr::Bad(_))` by synthesizing a fresh named binder `p#1` (`r is Err(p#1) && p#1 is OuterErr::Bad(_)`). Because `p#1 != "_"`, `types.rs` treats the outer `is` as binding a payload, falsely rejecting `r: borrow Result[OuterErr, Bytes]` with `E0115` and moving an owned `r: Result[OuterErr, Bytes]` (`E0102`) even when the inner variant mismatches—violating `R-MAT-6` (*"with no binder it moves nothing"*).
- **Exact compiler fix:**
  1. Add `fn has_user_binds(p: &Pat) -> bool` in `patlower.rs` (returns `false` when `names(p)` is empty, i.e., every leaf slot is `Pat::Wild`, `Pat::Lit`, or a 0-arg variant).
  2. When `has_user_binds(pat)` is `false` on `ExprKind::Is { scrut, pat, negated }`, `patlower::Pass::is_chain` emits synthetic tag-inspection binders prefixed with `p?_` (e.g., `p?_1`) instead of `p#1`. In `types.rs` (and `lower.rs`), any binder starting with `p?_` is typed as a **non-moving place borrow** of the scrutinee's payload slot (valid only inside the generated `&&` tag/literal conjunction, never accessible to user code). Thus `r is Err(OuterErr::Bad(_))` and `hdr is Some(Header { ver: 1, .. })` neither move an owned `r` (`0` `E0102`) nor fail on `borrow` scrutinees (`0` `E0115`).
  3. **Closing `B-2299` (`RT1-04`) in the same pass:** Before `patlower::run`, `resolve::Walk::pat` (`resolve.rs:416`) and `pkg::Matches::expr` (`pkg.rs:804`) recurse into `Pat::Or(alts)` and `Pat::Nest { ty, name, subs }`, ensuring private type downcasts inside nested patterns trigger `E1501` (`G6`) and foreign error matches without `_` trigger `E0506` (`G4`).

#### 2.3.3 Qualified Type Names `mod_name.TypeName` (`B-865`)

Today `resolve.rs:401` (`R5`) emits *"a type cannot be qualified yet: import only one of these modules in this file, or rename one of the types"* because `parser.rs` `ty_inner` (`line 2095`), struct literals, destructuring, and enum constructors read only a single identifier.

- **Grammar & Parser (`parser.rs`, `+1` production `QualType`):** Wherever an uppercase type or trait name is expected—`ty_inner`, `StructLit` (`m.Order { ... }`), `NewIn` (`m.Node.new_in(a, ...)`), `Stmt::LetFields` (`let m.Span { lo, hi } = s;`), `ExprKind::Variant` (`m.Status::Active`), `Pat::Variant`/`Pat::Nest` (`m.Status::Active`), type bounds (`[T: m.Repo]`), and `impl m.Repo for m.PgRepo`—if the current token is an identifier `m`, the next token is `Tok::Dot`, and the token after `.` is an `UpperCamel` identifier `T` (checked by `c.chars().next().is_some_and(|ch| ch.is_ascii_uppercase())`), the parser consumes `m.T` and stores `"m.T"` as the raw type/trait name.
  - **Zero ambiguity with expressions:** In expression position, `m.f` where `f` is `snake_case` remains field access `ExprKind::Field`; `m.T { ... }` and `m.T::V` are unambiguous because field names and method names are `snake_case` while type names are `UpperCamel` (and `resolve.rs` checks whether `m` is a local variable first: if `self.is_local("m")`, `m.T` is treated as field access on local `m`, preserving lexical shadowing rule `resolve.rs:18`).
- **Resolver (`resolve.rs`):** `Walk::use_type_name` splits `"m.T"` on `.`: looks up `m` in `cx.quals[self.file]` (else `E1402` *"unknown module qualifier `m`"*), checks `cx.types_of[target_mod].contains("T")` (else `E1402`), records `Ref { file, def_file: target_mod, item: "T", ... }` (so `pkg.rs` checks `E1501`, `E1502`, `E1505`, and `E0706` identically!), and rewrites `"m.T"` in place to the target module's internal name (`m$T` or `T`).

#### 2.3.4 Strict Referential Purity (`pure_domain = true` in `caiman.toml` and `@pure`)

In `prototype/src/checker.rs:46`, console, process, and channel builtins (`print`, `eprint`, `log`, `arg`, `exit`, `raw_input`, `raw_line`, `channel`, `try_recv`, `cancel`) return `Some(&[])` so [SIMPLICITY_DOCTRINE.md](SIMPLICITY_DOCTRINE.md) Layer 0 programs (`fn main() { print(2 + 3); }`) compile without effect annotations. However, in an enterprise DDD domain module ([DDD_CQRS_EVENT_SOURCING_ARCHITECTURE_SPEC.md](DDD_CQRS_EVENT_SOURCING_ARCHITECTURE_SPEC.md) §2.2), allowing `decide` or `evolve` to call `print`, `log`, `arg(0)`, or `exit(1)` breaks referential transparency, deterministic 10,000-seed replay, and safe side-effect-free query evaluation.

- **Two opt-in declarations (`+0` keywords):**
  1. **Package-wide (`caiman.toml`):** `pure_domain = true` marks every function and `impl` method in the package as `@pure` (unless explicitly exempted on a diagnostic formatter with `// allow: impure_helper reason="..."` only when `strict` permits, off by default).
  2. **Item-level attribute (`.cm`):** `@pure` on any `fn` or `trait` method signature (`@pure fn decide(...)`, `@pure trait RuleEval { fn eval(borrow self, x: Int): Bool; }`), validated under `R-META-1` (`E0707` if given arguments or placed on a struct/enum).
- **Exact compile-time enforcement (`checker.rs` + `types.rs`, reusing `E0301`):** A `@pure` (or `pure_domain = true`) function body must satisfy:
  1. **Zero effects:** Inferred and declared effect set must be `[]` (`E0301` on `Net`, `Disk`, `Clock`, `Rand`, `Suspend`, `Spawn`, `Foreign[X]`).
  2. **Ambient-builtin deny list:** Direct calls to `print`, `eprint`, `log`, `arg`, `exit`, `raw_input`, `raw_line`, `channel`, `try_recv`, `cancel`, `__cls_unwrap`, `__cls_audit_send`, `__unit`, and `__bench` are rejected with `E0301`:
     `error[E0301]: pure function 'decide' cannot call ambient host builtin 'print' (@pure / pure_domain = true) at line 42`
  3. **Transitive call & `?` conversion closure:** Every user function, `Convert::convert` invoked via `?`, `Registry` entry, or trait/`dyn` method called by a `@pure` function must itself be `@pure` (or reside in a `pure_domain = true` package / infer transitively ambient-free pure in the same package; cross-package callees must declare `@pure` or belong to `pure_domain = true`, else `E0301`). Local `var` mutation of value/parameter bindings (`evolve(var state: AccountState, ...)`) and pure `Bytes`/`Vec`/math builtins remain 100% legal because they are referentially transparent state transitions over explicit inputs.

#### 2.3.5 Zero-Overhead `derive` `EventCodec` & `Upcast[Old, New]` (`B-2485` / `R-DER-4`–`R-DER-6`)

Completing `R-DER-4`–`R-DER-6` ([CORE_CALCULUS.md](../spec/CORE_CALCULUS.md) §10, [DDD_CQRS_EVENT_SOURCING_ARCHITECTURE_SPEC.md](DDD_CQRS_EVENT_SOURCING_ARCHITECTURE_SPEC.md) §4.3 `O6`):

```caiman
@schema(version: 1, event_type: 2)
struct HoldPlacedV1 {
    hold_id: Int,
    amount_minor: Int,
}
derive Encode, Decode for HoldPlacedV1;

@schema(version: 2, event_type: 2, prev: HoldPlacedV1)
struct HoldPlacedV2 {
    hold_id: Int,
    amount_minor: Int,
    fencing_epoch: Int,
    audit_seq: Int,
}
derive Encode, Decode for HoldPlacedV2;

@pure
impl Upcast[HoldPlacedV1, HoldPlacedV2] for HoldPlacedV1 {
    fn upcast(self): HoldPlacedV2 {
        HoldPlacedV2 {
            hold_id: self.hold_id,
            amount_minor: self.amount_minor,
            fencing_epoch: 0,
            audit_seq: 0,
        }
    }
}
```

- **Compile-time checks (`E1002` / `E0707`):**
  1. `@schema(version: V, event_type: K [, prev: PrevTy])` requires `V >= 1`, `K >= 1`; if `V > 1`, `prev: PrevTy` is mandatory (`E1002`), `PrevTy` must carry `@schema(version: V - 1, event_type: K)`, and an explicit `@pure impl Upcast[PrevTy, CurTy] for PrevTy` must exist in the package (`R-DER-6`, `E1002`).
  2. Every field of an `@schema` event type must satisfy `pod_in` (`Int`, fixed-width ints, `Bool`, or nested `pod_in` structs/enums such as `Decimal128` / `Money128Parts`); `Str`, `Classified[...]`, `Bytes`, or handles fail with `E1002` (enforcing [DDD_CQRS_EVENT_SOURCING_ARCHITECTURE_SPEC.md](DDD_CQRS_EVENT_SOURCING_ARCHITECTURE_SPEC.md) `O4` physical PII isolation).
- **Zero-overhead static lowering (`mono.rs`):**
  - `derive Encode, Decode for T` emits plain, inlineable Caiman functions `T_encode_into(val: borrow T, out: var Bytes)` and `T_decode_slice(raw: borrow Bytes, off: Int): Result[DecodeError, T]` using constant-width big-endian `bytes_put_be`/`bytes_get_be` (`lane 115` `bswap` fast path, `0` heap allocations).
  - For the head version `V_max` of `event_type = K`, the compiler synthesizes a single-hop chain function per prior version `v in 1..V_max` (`upcast_K_v1_to_v2`, composing `v1 -> v2 -> ... -> vN` inline) and populates a static `Registry[Int, fn(borrow Bytes): Result[DecodeError, HeadEvent]]` keyed by `K * 1000 + schema_ver`. Stored `caiman_events`, `broker/s1` records, and `CMSNAP01` snapshots require **zero migration**.

---

## 3. Object Lifetimes & Compile-Time Zero-GC Dependency Injection (`@wire`)

### 3.1 Why Hidden Mutable Global Singletons Are Prohibited

In mainstream enterprise runtimes, dependencies are frequently wired via either:
1. **Hidden mutable global singletons (`Database.getInstance()`, `lazy_static!` globals):** Breaks referential reasoning ("a line means what it says"), introduces lock contention across threads, leaks live state between tests, prevents deterministic `--seed` parallel simulation, and hides startup/shutdown ordering bugs. Caiman already bans mutable globals at the core calculus level (`R-SND-7`, `E0407`).
2. **Runtime reflection / dynamic IoC containers (Spring `@Autowired`, `.NET` `IServiceProvider`, Guice):** Scans classpaths or builds hash-map descriptors at startup (hundreds of milliseconds to seconds of cold-start latency), defers missing-binding and cycle errors to runtime exceptions, allocates per-request DI scope dictionaries on a GC heap, and silently permits **captive dependencies** unless optional runtime validators happen to trigger.

Caiman replaces both with **Compile-Time Composition-Root Lifetimes (`@wire`)**: providers are ordinary typed functions; wiring is resolved, topologically sorted, lifetime-checked, and monomorphized at compile time into two plain structs (`AppScope` and `ReqScope`) with **`0` reflection, `0` service-locator hash maps, `0` heap closures, and `0` tracing GC**.

### 3.2 The Four Explicit Object Lifetimes & Generated C11 Scope Layout

```mermaid
flowchart LR
    subgraph App["1. app Lifetime (struct AppScope — Root Frame)"]
        direction TB
        CFG["AppConfig (immutable)"]
        TLS["TlsCtx (F2 handle)"]
        PGP["PgPool (Pool[PgConn])"]
        JWKS["Watch[Jwks] (atomic RC)"]
        ML["FraudModel (.rodata / mmap)"]
        LAZY_APP["Lazy[KmsClient] (OnceCell: ~1.5 ns Acquire)"]
        CFG --> TLS --> PGP
        CFG --> JWKS
    end

    subgraph Req["2. scoped Lifetime (struct ReqScope — C Stack + Request arena, 0 mallocs)"]
        direction TB
        SPAN["TraceSpan (stack POD)"]
        PRIN["Principal + Capability (arena / stack)"]
        RLS["TenantRls (stack POD)"]
        UOW["Lazy[PgUnitOfWork] (stack Option + 1-bit unwind mask)"]
        SPAN --> PRIN --> RLS --> UOW
    end

    subgraph Pool["3. pooled Lifetime (linear Lease[T])"]
        CONN["Lease[PgConn] (scrubbed + returned on_unwind)"]
        WS["Lease[MlnnWorkspace] (zeroed + returned on_unwind)"]
    end

    subgraph Trans["4. transient Lifetime (Direct Inlined Call)"]
        CMD["PlaceOrderHandler (0 heap, 0 indirection)"]
    end

    PGP ==>|"pool_acquire (on demand)"| CONN
    CONN --> UOW
    App -.->|"borrow AppScope (read-only)"| Req
    Req --> Trans
    Pool --> Trans
```

| Lifetime | Owner Scope | Memory Placement in C11 (`cgen.rs`) | Allocation Cost | Concurrency & Sharing Rule | Cleanup / Teardown Guarantee (`G1`, `G7`) | Canonical Caiman Examples |
|---|---|---|---|---|---|---|
| **`app`** | `AppScope` (constructed once at process startup in `role = "app"`) | Inline fields of `struct S_AppScope` on `main`'s root frame (or static `.rodata` for immutable weights). | Once at startup (`0` steady-state allocs). | Must be immutable or concurrency/shard-safe (`borrow T` lent to handlers; `Send` when shared across shards, `R-SND-1`). | Closed automatically in **exact reverse topological order (LIFO)** on `SIGTERM` drain, `AppScope.close()`, or partial-startup `Err` unwind. | `PgPool`, `TlsCtx`, `Watch[Jwks]`, `RateLimiter`, `ActorMesh`, `.rodata` `MlnnModel`. |
| **`scoped`** | `ReqScope` (one HTTP/gRPC request, Kafka record, or CQRS command) | **C stack** (`struct S_ReqScope` local in the connection riverflow step/body) + request's `arena req_arena budget N` (`R-REG-6`). | **`0` individual heap `malloc`s**; `O(1)` arena cursor reset on request exit. | Single-riverflow local (`!Send`, never crosses `spawn` or `Channel`; `E0202` / `E0103` on escape). | Resources closed in reverse topological order (LIFO) on request `return`, `?`, or cancellation `on_unwind`, **before** `req_arena` resets. | `TraceSpan`, `Principal`, `Capability`, `TenantRls`, `PgUnitOfWork`. |
| **`pooled`** | Borrowed within `ReqScope` from an `app`-lifetime `Pool[T]` | Pre-allocated ring slots inside `AppScope`'s `Pool[T]`; `Lease[T]` is a 24-byte stack linear resource token. | **`0` steady-state `malloc`s** (`O(1)` bounded ring pop/push). | Exclusive single owner (`resource type Lease[T]`, `R-OWN-7`) for the lease duration. | `reset_fn(&mut slot)` runs first (rolls back uncommitted SQL tx / zeroes workspace), then returns slot to `Pool[T]` in LIFO `close()` / `on_unwind`. | `Lease[PgConn]`, `Lease[MlnnWorkspace]`, `Lease[Bytes]`. |
| **`transient`** | Immediate call expression | Stack value / registers; constructor call inlined directly at use site (`always_inline` when small). | **`0` heap, `0` indirection, `0` scope slot.** | Stateless value or short-lived command handler taking `borrow` dependencies. | Standard R-TMP-2 / R-OWN-7 lexical drop at end of statement. | `PlaceOrderHandler`, `MoneyValidator`, stateless mappers. |

#### 3.2.1 `std/wire` Surface Types & Generated C11 `S_AppScope` / `S_ReqScope` Layout

`std/wire` (`layer = 2`, `depends = ["std"]`, `0` foreign C libraries) exposes the three generic lifetime primitives built over Section 2.1:

```caiman
enum PoolErr { AcquireTimeout, PoolClosed, ResetFailed }
impl Error for PoolErr { code: "E_POOL", retryable: true, personal: false }

// app-lifetime bounded resource pool (ring buffer of pre-warmed T slots + waiter FIFO)
resource type Pool[T] closes PoolErr { ... }

// pooled-lifetime linear lease (R-OWN-7, R-OWN-9): scrubbed + returned to Pool[T] on close/on_unwind
resource type Lease[T] closes PoolErr { ... }
pub fn pool_acquire[T](pool: borrow Pool[T], deadline_ms: Int): Result[PoolErr, Lease[T]] with Clock, Suspend;
pub fn lease_borrow[T](lease: borrow Lease[T]): borrow[lease] T;

// app-lifetime concurrent lazy cell (Singleflight, non-poisoning on Err, LIFO close on AppScope exit)
unique type OnceCell[E, T] { ... }

// scoped/pooled or app lazy handle injected into handlers (`lazy_get` awakens at most once)
struct Lazy[E, T] { slot_id: Int }
```

In emitted C11, `AppScope` and `ReqScope` compile to flat, pointer-chasing-free value structs with deterministic LIFO unwind masks:

```c
/* Generated for @wire_root(app_scope: AppScope, req_scope: ReqScope, ...) */
typedef struct S_AppScope {
    /* Eager `app` singletons in topological construction order (0 .. N_EAGER-1): */
    S_DbConfig             cfg;             /* rank 0: plain value */
    S_TlsCtx               tls;             /* rank 1: F2 resource handle */
    S_Pool__PgConn         pg_pool;         /* rank 2: resource type Pool[PgConn] */
    S_Watch__Jwks          jwks;            /* rank 3: atomic shared-bit handle */
    /* Lazy `app` singletons (OnceCell[E, T]): */
    __cm_once_KmsClient    lazy_kms;        /* dynamic rank pushed onto __init_order_stack on READY */
    uint16_t               __init_order_stack[8];
    _Atomic uint16_t       __init_count;
    int64_t                f_rt_serial;     /* R-OWN-7 linear resource serial of AppScope itself */
} S_AppScope;

/* Stack-allocated per request inside connection riverflow + lexical `arena req_arena budget 16384`: */
typedef struct S_ReqScope {
    const S_AppScope      *app;             /* non-owning read pointer to AppScope */
    rt_arena              *req_arena;       /* O(1) bulk-reset scratch region for request DTOs/claims */
    uint64_t               __unwind_mask;   /* bit k == 1 iff slot k is live and must close in LIFO order */
    /* Eager `scoped` slots (stack-inline, 0 malloc): */
    S_TraceSpan            trace_span;      /* bit 0 */
    S_Principal            principal;       /* plain opaque witness in req_arena / stack */
    S_TenantRls            tenant_rls;      /* plain POD struct */
    /* Lazy `scoped` & `pooled` slots (`Option[T]` inline on stack, tag == 0 until first `lazy_get`): */
    struct { uint8_t tag; S_Lease__PgConn   some; } lazy_pg_conn;   /* bit 1 */
    struct { uint8_t tag; S_PgUnitOfWork    some; } lazy_pg_uow;    /* bit 2 (depends on bit 1) */
    struct { uint8_t tag; S_PgOrderRepo     some; } lazy_order_repo;/* plain view over bit 2 */
} S_ReqScope;
```

**Partial-startup LIFO rollback guarantee (`AppScope`):** Inside `cm__wire_app(...)`, if `provide_pg_pool` (rank 2) returns `Err(e)`, the generated error branch closes `tls` (rank 1) before returning `Err(convert(e))`. Once `wire_app` returns `Ok(app)`, `AppScope.close()` (and `AppScope`'s `on_unwind`) first pops `__init_order_stack` backwards to close every awakened `OnceCell`, then closes eager resources in strict reverse rank `3 -> 2 -> 1`.

---

### 3.3 Compile-Time `Lazy[T]` (`0` Reflection, `0` GC, `0` Heap Closures)

Many requests reject early (rate limit, auth failure, idempotency cache hit, pure `decide` validation error) without ever touching Postgres, KMS, or an ML workspace. `Lazy[E, T]` defers construction until the first access while keeping `0` heap closures and `100%` deterministic LIFO cleanup. Because `scoped`/`pooled` and `app` have distinct concurrency invariants, `@wire` lowers `Lazy` to two specialized zero-GC representations:

#### 3.3.1 `Lazy` for `scoped` and `pooled` Dependencies (`1 ns` Branch, `0` Locks, Bitmask Unwind)

Inside `ReqScope`, only one riverflow owns the scope (`!Send`). Therefore `Lazy` needs **zero atomics, zero mutexes, and zero heap closures**:

1. **C11 layout inside `struct S_ReqScope`:**
   - An inline `Option[T]` field (`uint8_t tag; T some;`), zero-initialized to `tag = 0` (`None`) on `ReqScope` entry.
   - One bit `(1ULL << K)` in `uint64_t __unwind_mask` inside `S_ReqScope` (if a `ReqScope` ever declares `> 64` lazy resources, `cgen` emits `uint64_t __unwind_mask[N_WORDS]`).
2. **Monomorphized `lazy_get` fast path (`~1 ns` judgement, credence 85%, `0` locks):**
   Instead of storing a closure pointer, the compiler generates a typed accessor per wired slot (`ReqScope_get_pg_uow(const S_AppScope *app, S_ReqScope *req)`):

   ```c
   static inline cm_Res_AppErr_Borrow_PgUnitOfWork
   ReqScope_get_pg_uow(const S_AppScope *app, S_ReqScope *req) {
       if (__builtin_expect(req->lazy_pg_uow.tag == 0, 0)) {
           /* Transitively awakens any uninitialized scoped/pooled prerequisites first */
           cm_Res_AppErr_Lease_PgConn conn_r = ReqScope_get_pg_conn(app, req);
           if (conn_r.tag != 0) {
               return (cm_Res_AppErr_Borrow_PgUnitOfWork){ .tag = 1, .err = conn_r.err };
           }
           cm_Res_AppErr_PgUnitOfWork r = cm__provide_uow(conn_r.ok, &req->tenant_rls);
           if (r.tag != 0) {
               return (cm_Res_AppErr_Borrow_PgUnitOfWork){ .tag = 1, .err = r.err };
           }
           req->lazy_pg_uow.some = r.ok;
           req->lazy_pg_uow.tag  = 1;
           req->__unwind_mask   |= (1ULL << SLOT_PG_UOW); /* armed ONLY on Ok! */
       }
       return (cm_Res_AppErr_Borrow_PgUnitOfWork){ .tag = 0, .ok = &req->lazy_pg_uow.some };
   }
   ```

3. **Selective LIFO teardown:** On `ReqScope` exit (`return`, `?`, or riverflow cancellation `fN_drop`), the generated epilogue tests bits in **strictly decreasing topological index** (`K = MAX_SLOT .. 0`):
   ```c
   if (req->__unwind_mask & (1ULL << SLOT_PG_UOW)) {
       req->__unwind_mask &= ~(1ULL << SLOT_PG_UOW);
       (void)cm__PgUnitOfWork_close(req->lazy_pg_uow.some); /* or on_unwind on cancel */
   }
   if (req->__unwind_mask & (1ULL << SLOT_PG_CONN)) {
       req->__unwind_mask &= ~(1ULL << SLOT_PG_CONN);
       (void)cm__Lease__PgConn_close(req->lazy_pg_conn.some);
   }
   ```
   **Key guarantee:** An HTTP request rejected by JWT validation or pure `decide()` never sets `SLOT_PG_CONN` or `SLOT_PG_UOW`, acquiring **zero** database connections and executing **zero** `close()` calls on exit.

#### 3.3.2 `Lazy` for `app` Dependencies (`OnceCell[E, T]`: `~1.5 ns` Acquire Fast Path, Singleflight, Non-Poisoning)

An `app`-lifetime `Lazy` dependency (for example, an optional Cloud KMS client or secondary analytics pool) may be touched concurrently by many riverflows on a shard (or across shards). Lowering uses a static `OnceCell[E, T]` slot embedded in `S_AppScope`:

```c
/* States of OnceCell[E, T] */
#define CM_ONCE_UNINIT  0u
#define CM_ONCE_RUNNING 1u
#define CM_ONCE_READY   2u

typedef struct {
    _Atomic uint8_t  state;        /* Acquire load on fast path; Release store on READY / reset */
    uint8_t          sharded_lock; /* spin/park guard protecting wait_q transitions only */
    uint16_t         app_unw_rank; /* assigned from atomic AppScope init counter on READY */
    rt_waitlist      wait_q;       /* riverflows suspended awaiting Singleflight leader */
    S_KmsClient      value;        /* valid iff state == CM_ONCE_READY */
} __cm_once_KmsClient;
```

**Exact `OnceCell[E, T]` protocol & invariants:**
1. **Hot steady-state read (`~1.5 ns` judgement, credence 80%, `0` locks):**
   ```c
   if (__builtin_expect(atomic_load_explicit(&cell->state, memory_order_acquire) == CM_ONCE_READY, 1)) {
       return (cm_Res_KmsErr_Borrow_KmsClient){ .tag = 0, .ok = &cell->value };
   }
   ```
   Compiles to a single `ldarb` + `cmp` + `b.ne` on `aarch64` and `movzbl` + `cmp` + `jne` on `x86_64`.
2. **Cold-start Singleflight coalescing:** The first riverflow observing `CM_ONCE_UNINIT` transitions `state` to `CM_ONCE_RUNNING` and runs the generated provider `cm__provide_kms_client(app)`. Any concurrent riverflow arriving while `state == CM_ONCE_RUNNING` enqueues onto `cell->wait_q` and returns `RT_SUSP` (yielding the shard reactor cleanly without blocking the OS thread!).
3. **Non-poisoning on `Err(e)` or leader cancellation ([FAILURE_MODEL.md](FAILURE_MODEL.md) Category 2):**
   - Unlike Rust's `std::sync::Once` poisoning or JVM `ExceptionInInitializerError` (which permanently bricks the process after a transient startup network blip), if `cm__provide_kms_client(app)` returns `Err(e)`:
     - `cell->value` is **not** written and no `AppScope` unwind slot is armed.
     - `cell->state` resets to `CM_ONCE_UNINIT` (`memory_order_release`).
     - Waiters in `cell->wait_q` are woken: under Singleflight error-sharing (`Owner Decision O5`), in-flight coalesced callers of that failed attempt receive a copy of `Err(e)` (since `E` is a plain value implementing `Error`), and the next subsequent request retries cleanly from `CM_ONCE_UNINIT`!
   - **Leader cancellation handoff (`G7`):** If the Singleflight leader riverflow is cancelled at a `Suspend` point while `state == CM_ONCE_RUNNING` and `cell->wait_q` is non-empty, the leader's cancel unwinder resets `state = CM_ONCE_UNINIT` and wakes the head waiter in `cell->wait_q` to become the new leader (`0` stranded waiters, `0` deadlocks).
4. **LIFO `AppScope` shutdown registration:** When initialization succeeds (`Ok(val)`), the leader writes `cell->value = val`, pushes `SLOT_KMS_CLIENT` onto `app->__init_order_stack[app->__init_count++]` (atomic fetch-add), stores `CM_ONCE_READY` with `memory_order_release`, and wakes all `cell->wait_q` riverflows. On `SIGTERM` / `AppScope.close()`, `AppScope` pops `__init_order_stack` in **exact reverse initialization order (LIFO)**, closing only the `OnceCell` singletons that actually reached `CM_ONCE_READY`.

---

### 3.4 Static Wiring, Anti-Captive-Dependency DAG Checker & 1-Line `--seed` Swaps (`@wire`)

#### 3.4.1 Surface Syntax in `.cm` (`+0` Keywords, Registered Attributes under `R-META-1`)

Providers are ordinary typed functions annotated with `@wire(...)`. Composition roots are declared in `role = "app"` (`layer = 7`) or test files with `@wire_root(...)` and `@wire_test(...)`:

```caiman
// In orders_adapters/pg_repo.cm (layer = 6, role = "adapter")
@wire(lifetime: "app")
pub fn provide_pg_pool(cfg: borrow DbConfig, tls: borrow TlsCtx): Result[PgError, Pool[PgConn]] with Net, Suspend {
    pg_pool_open(cfg, tls)
}

@wire(lifetime: "pooled")
pub fn acquire_pg_conn(pool: borrow Pool[PgConn]): Result[PoolErr, Lease[PgConn]] with Clock, Suspend {
    pool_acquire(pool, 2000)
}

@wire(lifetime: "scoped", lazy: true)
pub fn provide_uow(conn: own Lease[PgConn], rls: borrow TenantRls): Result[PgError, PgUnitOfWork] with Net, Suspend {
    pg_uow_begin(conn, rls.tenant_id)
}

@wire(lifetime: "scoped", lazy: true, bind: OrderRepo)
pub fn provide_order_repo(uow: borrow PgUnitOfWork): PgOrderRepo {
    PgOrderRepo { uow_id: uow.tx_id() }
}

// In orders_application/handler.cm (layer = 5, role = "application" — zero Postgres imports!)
@wire(lifetime: "transient")
pub fn handle_place_order(
    repo: borrow dyn OrderRepo,
    clock: borrow dyn ClockPort,
    cmd: PlaceOrderCmd
): Result[AppErr, OrderReceipt] with Net, Suspend {
    let now = clock.now_ms();
    // ... load aggregate via `repo`, run `@pure decide`, persist events ...
    Ok(OrderReceipt { order_id: cmd.order_id, at_ms: now })
}

// In app/main.cm (layer = 7, role = "app" — the explicit Composition Root)
@wire_root(
    app_scope: AppScope,
    req_scope: ReqScope,
    providers: [
        provide_pg_pool,
        acquire_pg_conn,
        provide_uow,
        provide_order_repo,
        provide_system_clock,
        handle_place_order,
    ]
)
pub fn wire_app(cfg: DbConfig, tls_cfg: TlsConfig): Result[AppErr, AppScope] with Net, Suspend;

// In tests/place_order_sim_t.cm — 1-line deterministic `--seed` Hexagonal Port override!
@wire_test(
    base: wire_app,
    replace: [
        OrderRepo => provide_inmem_order_repo,
        ClockPort => provide_sim_clock,
    ]
)
fn wire_sim(): Result[AppErr, AppScope];
```

Note how `wire_sim` replaces `OrderRepo` with `provide_inmem_order_repo`: because `provide_order_repo`, `provide_uow`, `acquire_pg_conn`, and `provide_pg_pool` are unreachable from `handle_place_order` once `OrderRepo` is rebound, the DAG pruner drops the entire Postgres/TLS subgraph from `wire_sim`, and `mono.rs` devirtualizes `borrow dyn OrderRepo` straight to `InMemOrderRepo`—running 10,000 `--seed` tests in memory with **zero network sockets, zero TLS shims, and zero mock reflection**!

#### 3.4.2 Compile-Time Wiring DAG Verification Rules (4 Hard Checks)

`wirelower.rs` (running after `resolve.rs` and `pkg.rs` manifest loading, before `checker.rs` and `mono.rs`) constructs the directed provider graph $G = (V, E)$ for each `@wire_root` / `@wire_test` and enforces four compile-time rules:

1. **Completeness & Uniqueness (`E0601` / `E1402`):**
   - Every parameter of a wired provider (unless listed as an explicit root input parameter of `wire_app(...)` or `ReqScope.begin(...)`, such as `DbConfig` or `Principal`) must resolve to **exactly one** provider in `V` matching type `T` (or `bind: Trait` for `dyn Trait`).
   - Missing provider -> `E0601` naming the consumer function, parameter, and missing type/port.
   - Two providers for the same type/port in one root -> `E1402` naming both functions and their lines.
2. **Acyclicity Across Both Eager and `Lazy` Edges (`E1503`):**
   - Tarjan's strongly connected components algorithm runs over $G$ **including `Lazy[E, T]` dependencies**.
   - Any cycle (`A -> B -> A` or `A -> Lazy[E, B] -> A`) fails compilation with `E1503` printing the exact provider chain:
     `error[E1503]: dependency cycle in @wire_root 'wire_app': provide_a -> Lazy[AppErr, B] (provide_b) -> provide_a at line 48`
   - Why `Lazy` cycles are banned too: a `scoped` `Lazy` cycle recurses infinitely on stack, and an `app` `OnceCell` cycle deadlocks its own Singleflight `wait_q`.
3. **Anti-Captive-Dependency Lattice Rule (`E0202`):**
   Define the lifetime rank $\ell$:
   $$\ell(\text{app}) = 0 < \ell(\text{scoped}) = 1 \le \ell(\text{pooled}) = 1 < \ell(\text{transient}) = \text{effective}$$
   For a `transient` provider $p$, its **effective capture rank** is defined recursively over its transitive dependencies $D(p)$:
   $$\ell_{\text{eff}}(p) = \max\left(\{0\} \cup \{\ell_{\text{eff}}(d) \mid d \in D(p)\}\right)$$
   where $\ell_{\text{eff}}(q) = 0$ for `app` and $\ell_{\text{eff}}(q) = 1$ for `scoped` and `pooled`.
   **Hard Rule (`R-WIR-3` -> `E0202`):** For every edge $u \to v$ in $G$ (**including `Lazy` edges**), if $u$ has declared lifetime `app` ($\ell(u) = 0$) and $\ell_{\text{eff}}(v) > 0$, compilation fails with `E0202`:
   ```text
   error[E0202]: captive dependency in @wire_root `wire_app`: `app`-lifetime provider `provide_billing_cache`
   cannot depend on `scoped`-lifetime `TenantRls` (via `Lazy[AppErr, TenantRls]`) because `AppScope` outlives `ReqScope` at line 31
   help: change `provide_billing_cache` to `lifetime: "scoped"`, or inject `app`-lifetime `Pool[PgConn]` and pass `TenantRls` per call
   ```
   Notice that `transient` helpers cannot launder a captive dependency either: if `app` provider `A` depends on `transient` `H`, and `H` depends on `scoped` `S`, then $\ell_{\text{eff}}(H) = 1 > 0$, so `A -> H` is rejected with `E0202` naming the path `A -> H -> S`! Conversely, a `scoped` or `pooled` provider may freely borrow any `app` dependency ($\ell(\text{app}) = 0 \le 1$).
4. **Hexagonal & Bounded-Context Enforcement (`E1504`, `E1501`, `E0707`):**
   - `@wire_root` is legal only in packages with `role = "app"` (or highest `layer`, or inside `test` modules); placing `@wire_root` inside a `domain` or `ports` package fails with `E1504`.
   - Every provider referenced in `providers: [...]` from another package must be listed in that package's `exposes` (`E1501`) and `depends` (`E1502`), with `dl < l` (`E1504`).
   - `caiman-proto --emit-contexts --json` (and `--audit`) exports the verified wiring DAG, provider lifetimes, lazy flags, and devirtualized port bindings as machine-readable audit evidence.

---

## 4. Guarantees (`G1..G8`), Failure Model, and `--seed` Deterministic Simulation

### 4.1 Mapping to [ARCHITECTURE.md](ARCHITECTURE.md) Guarantees `G1..G8`

| Guarantee | How This Specification Preserves & Strengthens It |
|---|---|
| **G1 (Memory safety)** | Generic structs/enums re-verify `R-OWN-7`–`R-OWN-10` per concrete instance (`E0108`/`E0109`). `borrow dyn` is second-class (`E0103`/`E0105`). `unique dyn` carries an infallible `vt->drop` run on every exit and cancel unwind. `B-2310` `p?_` tag borrows cannot escape. Anti-captive-dependency check (`E0202`) prevents `AppScope` from holding dangling `ReqScope` arena/stack pointers or leaked `Pool` leases. |
| **G2 (Isolation / no races)** | `dyn Trait` is `!Send` unless `trait Trait: Send` (`E0403`). `ReqScope` is riverflow-local (`!Send`), so `scoped` `Lazy` needs `0` locks and cannot race. `AppScope` `Lazy` uses atomic `Acquire`/`Release` `OnceCell` with shard-safe Singleflight waitlists; `R-SND-7` (`E0407`) still bans mutable globals. |
| **G3 (Effect honesty)** | `@pure` and `pure_domain = true` close the `print`/`eprint`/`log`/`arg`/`exit` ambient escape (`E0301`). Generated `AppScope`, `ReqScope`, and `Lazy` accessors propagate the exact union of their underlying provider effects (`E0301`). |
| **G4 (Failure discipline)** | Every fallible provider returns `Result[E, T]` (error type first, `R-RES-1`). Partial startup failure at `AppScope` provider $k$ closes already-initialized providers $k-1 \dots 0$ in LIFO order before propagating `Err(e)`. `B-2299` enforces `E0506` (`_` on foreign error enums) inside nested patterns. |
| **G5 (Type discipline)** | Generic `impl`s enforce orphan (`E0602`) and non-overlap (`E0603`) coherence; kind `*` is enforced with `E0601` (`B-2307`). `Classified[T]` remains rejected in `@schema` POD event derivation (`E1002`) and logging (`E0406`). |
| **G6 (Boundaries)** | `unsealed dyn Trait` lets `domain`/`ports` (`layers 3..4`) stay 100% free of `adapters` (`layer 6`) (`E1504`). `mod_name.TypeName` (`B-865`) and `B-2299` nested-pattern checks route every cross-module type reference through `pkg.rs` (`E1501`, `E1502`, `E1505`, `E0706`). |
| **G7 (Cancellation & termination)** | `ReqScope` unwind mask and `AppScope` LIFO init stack integrate directly with `R-CAN-2` / `R-CAN-4` riverflow cancellation. Cancelled Singleflight `OnceCell` leaders hand off leadership to the next waiting riverflow instead of wedging `wait_q`. Polymorphic monomorphization depth (`<= 32`) and `@wire` cycle bans (`E1503`) guarantee termination. |
| **G8 (Execution target)** | Generic monomorphization and `@wire` lower entirely to standard HIR/MIR functions before target emission (`R-TGT-1` `host` default unchanged). |

### 4.2 Failure Modes ([FAILURE_MODEL.md](FAILURE_MODEL.md))

| Failure Scenario | Category ([FAILURE_MODEL.md](FAILURE_MODEL.md)) | Exact Runtime / Compiler Behavior |
|---|---|---|
| `AppScope` eager provider $k$ of $N$ fails at startup (`Err(PgError::AuthDenied)`) | Cat. 3 (Permanent external) | Generated `wire_app` immediately runs `.close()` on initialized eager providers $k-1 \dots 0$ in LIFO order, frees partial buffers, and returns `Err(converted_err)` (`live_allocs == 0`). |
| `AppScope` `Lazy` (`OnceCell`) fails cold-start init (`Err(NetTimeout)`) | Cat. 2 (Transient external) | **Non-poisoning:** resets `state` from `RUNNING` to `UNINIT`, wakes coalesced Singleflight waiters with `Err`, records `0` entry in `__init_order_stack`, and allows clean retry on next request. |
| Singleflight leader riverflow is cancelled mid-`Suspend` during `OnceCell` init | Cat. 5 (Cancellation signal) | Leader unwinds its own partial resources (`on_unwind`), resets `state = UNINIT`, and wakes head waiter in `wait_q` to assume leadership (`0` hangs). |
| `Pool[T]` exhausted when `ReqScope` awakens `Lazy` `Lease[PgConn]` | Cat. 4 / 6 / 17 (Deadline / Exhaustion) | Bounded wait up to request `deadline_ms`; on expiry returns `Err(PoolErr::AcquireTimeout)` (`retryable: true`), leaving `SLOT_PG_CONN` bit `0` in `__unwind_mask` (`0` spurious release). |
| `ReqScope` arena exceeds `budget N` (`R-REG-8`) | Cat. 6 / 8 (Resource budget) | Stops the offending request riverflow cleanly (`arena budget exceeded`), runs LIFO `on_unwind` on all armed `__unwind_mask` resources first, then frees `req_arena` pages; shard continues serving other requests. |
| Corrupt or unknown historical `schema_ver` byte frame in `Upcast` (`B-2485`) | Cat. 10 (Data corruption) | Generated `Decode` / `UPCASTERS.call(...)` returns `Err(DecodeError)` / `None` (mapped to `Err(ProjErr::CorruptPayload)`, fail-stop for partition; `0` out-of-bounds reads, `R-BYT-4`). |
| Captive dependency (`app -> scoped`), DI cycle, or impure `print` in `@pure` | Cat. 18 (Build error) | Rejected at compile time (`E0202`, `E1503`, `E0301`) with actionable `help:` line before any binary is emitted. |

### 4.3 `--seed` Deterministic Simulation Strategy

Every mechanism in this specification is verified deterministically under `CAIMAN_SEED` (`lane 077` seeded C & interpreter riverflow scheduler) and `--test-clock` (`lane 081`):

1. **1,000-Seed `OnceCell` Singleflight Chaos Suite:** Spawn `16` concurrent riverflows racing on `Lazy[KmsErr, KmsClient]` inside `AppScope` while a fault-injected provider fails on attempts `1..3`, suspends across `yield()`/`test_clock_advance(50)`, and cancels the leader riverflow on attempt `2`. Invariants checked across all `1,000` seeds on interpreter, MIR, and C (`gcc -O2` + ASan/LSan): (a) at most `1` concurrent provider execution while `RUNNING`, (b) `0` permanently poisoned cells, (c) `0` stranded waiters, (d) exact `1` `KmsClient.close()` on `AppScope.close()`, and (e) `live_allocs == 0` at exit.
2. **1,000-Seed `ReqScope` Interleaved Cancellation & LIFO Unwind Suite:** Execute randomized request paths awakening subsets of `8` `Lazy` `scoped` and `pooled` dependencies (`2^8 = 256` subset combinations) with cancellation injected at every suspension point. Verify via deterministic trace log that `close()` / `on_unwind` fires **if and only if** the slot awakened (`Ok`), in strict reverse topological order, returning `100%` of `Lease[T]` tokens to `Pool[T]`.
3. **10,000-Seed Pure Hexagonal Port Swap (`@wire_test` + `@pure`):** Compile the 5-layer DDD ledger handler once with `@wire_test(base: wire_app, replace: [OrderRepo => InMemOrderRepo, ClockPort => SimClock])`, verify `--emit-mono-stats` confirms `100%` devirtualization of `dyn OrderRepo` and `dyn ClockPort`, and assert bit-identical event/upcast state hashes across interpreter, `--run-mir`, and `--run-c` over `seed = 0..9999`.

---

## 5. Pre-Registered Benchmarks, Cost Model & Reversal Triggers

Per [DECISIONS.md](../../DECISIONS.md) 62.3, 73.1, 87.2, 118.64, and 118.65, every benchmark report must record compiler commit, source SHA-256, `"C via gcc -O2"`, host identity, and paired intervals. Instruction counts (`instructions:u`) are the primary gate metric on loaded/shared hosts; predictions must be registered in `bench/primitives/predictions.json` before first measurement.

| Kernel / Measurement ID | Workload (`"C via gcc -O2"`, release) | Cost-Model Instruction / Allocation Bar (Set Before Start) | Latency / Cycle Expectation (`judgement (unverified)`) | Reversal Trigger |
|---|---|---|---|---|
| **`K5-generic-data`** | `10^7` ops over monomorphized `Page[Int]` & `Validated[Err, Int]` vs hand-written `IntPage` | **`0.0%` delta** (`+-0.5%` alignment noise) in `instructions:u`; **`0` extra heap allocs** (`byte-identical` post-`mono` C struct layout). | Identical cycles (`credence 95%`). | If monomorphized `StructDef` binary size on the std + broker corpus grows `> 15%`, enable shared pointer-erased backing helpers for large cold methods (`O2`). |
| **`K5-open-dyn`** | `10^7` shuffled calls across `4` cross-package adapters via `borrow dyn Port` (`16 B` fat ptr) | `<= 1.15x` `lane 035` sealed-switch `K5` (`111.0 instr/call` baseline) and **`0` heap allocs/call** (`1` vtable load + `1` indirect call). | `~2–5 ns/call` hot L1 vtable (`judgement (unverified), credence 75%`). | If indirect branch misprediction on shuffled `2..4`-impl workloads exceeds tag-switch by `> 25%` in whole-program binaries, auto-lower `<= 4`-impl closed worlds to tag switches in `mono.rs`. |
| **`K5-devirt-port`** | `10^7` calls through `borrow dyn OrderRepo` under `wire_app` / `wire_test` (`1` active impl) | Matches static generic `K5` (`62.7 instr/call` baseline, within `+-1.0%`), **`0` vtable loads** in emitted C (`100%` devirtualized). | `~0.5–1.5 ns/call` inlined (`judgement (unverified), credence 85%`). | If any single-implementor `@wire_root` leaves a residual `vt->m(...)` indirect call in `--emit-c`, fail the `DI-07` blocking check. |
| **`K-wire-reqscope`** | `10^6` `ReqScope` open + `2` eager `scoped` (`stack` + `arena`) + `2` unawakened `Lazy` + `1` awakened `Lazy` `Lease[T]` + close | **`0` `rt_alloc`/`malloc` calls per request** (`CAIMAN_STATS_JSON` `allocs_per_op == 0`); `<= 45 instructions:u` overhead vs hand-written C locals. | `< 15 ns` total `ReqScope` lifecycle (`judgement (unverified), credence 75%`); awakened `Lazy` hit `~1.0 ns` (`credence 85%`). | If `ReqScope` stack frame exceeds `4 KiB` on deep service graphs, allocate `S_ReqScope` as the first header block inside `req_arena` (`O(1)` bump, still `0` `malloc`s). |
| **`K-lazy-app-once`** | `10^7` hot-path `OnceCell` reads on initialized `app`-lifetime `Lazy` | `<= 6 instructions:u` per `lazy_get` (`ldarb`/`mov` + `cmp` + branch), **`0` atomic RMWs**, **`0` locks**. | `~1.5 ns/read` (`judgement (unverified), credence 80%`). | If `_Atomic uint8_t` `Acquire` load shows cross-core cache-line bouncing (impossible without writes, verify on 8-shard Linux arm64/x86_64), pad `OnceCell` to `64 B` cache line. |
| **`K-front-100k-wire`** | Compiler front end (`parse` + `resolve` + `wirelower` + `checker` + `types` + `mono`) on 100k-LOC 50-package synthetic repo (`M1` baseline `379 ms`) | Total front-end wall/instruction delta **`<= +8%`** (`<= +30 ms` over `379 ms` release median of 7; `wirelower` DAG pass `< 2 ms`). | `< 2 ms` for `500`-provider Tarjan + lattice pass (`judgement (unverified), credence 90%`). | If generic type re-checking exceeds `+8%` front-end budget, cache parametric `StructDef`/`EnumDef` field graphs by canonical `(TypeId, KindSignature)` tuple. |

---

## 6. Open Owner Decisions (`O1..O6`)

| ID | Question | Options & Concrete Trade-Offs | Clear Recommendation | Reversal Trigger |
|---|---|---|---|---|
| **O1** | **`with Suspend` methods on unsealed `dyn Trait` (`R-RVR-5`)** | **(A) Closed-world union-frame lowering + open `--emit-lib` refusal (`E0611`):** Zero heap frame allocs in Caiman binaries/tests (compiler knows all linked adapters in `mono.rs` and builds a stackless union sub-frame); refuses `with Suspend` on `dyn` only across dynamic C shared-library boundaries.<br>**(B) Per-call pooled child frame (`vt->m_new`) everywhere:** Works even across `dlopen` plugins, at the cost of `1` slab frame push/pop per suspending `dyn` call.<br>**(C) Ban `with Suspend` on all unsealed `dyn Trait` (`E0611`):** Simplest compiler, **breaks** cross-package async `dyn OrderRepo` (`Net, Suspend`), forcing generic `[R: OrderRepo]` infection through all application handlers. | **Recommend Option A** (with **B** reserved for `--emit-lib` only if needed post-v1). Gives Hexagonal `borrow dyn OrderRepo` full `Net, Suspend` support in binaries and tests with **zero heap frame allocations** and zero generic viral bloat. | A v1 deliverable requires loading an unknown `with Suspend` Caiman trait implementation dynamically via `dlopen` (`--emit-lib`) -> add **Option B** vtable stepper slots for `--emit-lib` targets. |
| **O2** | **Generic type compilation strategy (`struct S[T]`, `enum E[T]`)** | **(A) 100% compile-time monomorphization (`Type$Arg1_Arg2`):** Exact C value layout, zero boxing, zero pointer chasing, full `R-OWN-10` per-instance linearity.<br>**(B) Type-erased `void*` boxing (Java/Go-style fallback):** Smaller C code size on dozens of instantiations, adds heap boxing and breaks zero-alloc `pod_in` `Vec[T]` / `ReqScope` stack layout. | **Recommend Option A (100% monomorphized)**, tracked by `--emit-mono-stats` and recursion depth cap `32`. Preserves Caiman's zero-GC value semantics and `R-OWN-7` linear resource tracking. | Whole-program compiled binary size on a real service exceeds `32 MiB` stripped due to container bloat -> share type-erased cold helper routines (resize/debug-print) behind monomorphized inline headers. |
| **O3** | **Strict Referential Purity (`pure_domain` & `@pure`) default on `role = "domain"`** | **(A) Explicit `@pure` attribute + opt-in `pure_domain = true` in `caiman.toml`:** Zero surprise for existing packages; enterprise DDD domains turn on `pure_domain = true` in one manifest line (`+0` breakage on existing corpus).<br>**(B) Mandatory on every `role = "domain"` package immediately:** Stronger default, breaks developers temporarily inserting `print()` while debugging a domain function unless they add `// allow:`. | **Recommend Option A** for v1 (`pure_domain = true` opt-in in `caiman.toml`, `@pure` per function/trait, and `caiman new --pattern hexagonal` scaffolds `pure_domain = true` by default). | Blind-author or audit runs find ambient `log`/`print`/`exit` leaks in `role = "domain"` packages lacking `pure_domain = true` -> promote `pure_domain = true` to default when `role = "domain"` (with `debug_print` allowed only in `caiman test`). |
| **O4** | **Dependency Injection surface (`@wire` vs new keyword DSL vs external CLI)** | **(A) `+0`-keyword `@wire` / `@wire_root` / `@wire_test` toolchain attributes (`R-META-1`):** Zero new keywords (`30/35` preserved), checked inside the compiler front end with exact line numbers (`E0202` captive dep, `E1503` cycle), zero external build step.<br>**(B) Dedicated `wire AppScope { ... }` keyword block:** Adds `1–3` reserved keywords for a Layer-4-only composition-root feature, violating [SIMPLICITY_DOCTRINE.md](SIMPLICITY_DOCTRINE.md) §6 cut list (`wire` was explicitly cut as a keyword!).<br>**(C) External codegen CLI (`caiman-wire gen`):** Stale generated files in git and worse error spans. | **Recommend Option A (`+0` keywords, compiler-checked `@wire` attributes).** Respects [SIMPLICITY_DOCTRINE.md](SIMPLICITY_DOCTRINE.md) §6 cut list (`wire` is NOT a keyword) while giving instant compile-time `E0202`/`E1503` diagnostics and `--emit-wire` inspectability. | Attribute arguments exceed 6 keys or users struggle to read `@wire_root` lists in blind-author trials -> emit explicit `.cm` wiring code via `caiman fix --materialize-wire` for teams preferring hand-maintained roots. |
| **O5** | **`AppScope` `Lazy` (`OnceCell`) transient `Err(e)` Singleflight behavior** | **(A) Non-poisoning Singleflight (share `Err(e)` with coalesced batch, immediately reset `UNINIT` for next caller):** Prevents thundering-herd DB/KMS stampede during an active timeout while never permanently poisoning the process.<br>**(B) Sticky poisoning (Rust `Once` / JVM static-init style):** Process stays broken until pod restart after one startup network blip.<br>**(C) Immediate cascade retry by every queued waiter on leader `Err`:** `N` queued waiters hammer a struggling DB sequentially `N` times. | **Recommend Option A (non-poisoning + batch error share).** Callers needing backoff combine the provider with `std/resilience` circuit breaker ([STD_RESILIENCE.md](../spec/STD_RESILIENCE.md)). | High-RPS ingress hammers a fast-failing (`< 100 us`) `UNINIT` provider between batches -> add optional `retry_cooldown_ms: Int` parameter on `OnceCell` using monotonic clock (`Clock`). |
| **O6** | **`B-2485` (`R-DER-6`) `EventCodec` & `Upcast[Old, New]` delivery vehicle** | **(A) Compiler `@schema` + `derive Encode, Decode` + `@pure impl Upcast[Old, New]` lowering in `mono.rs`:** `+0` keywords (`derive` is already in `R-DER-1`), compile-time `E1002` version-chain & `pod_in` PII verification, lowers to `Registry[Int, UpcastFn]` (`0` reflection, `0` migration).<br>**(B) Offline `caiman gen-codec` CLI emitting `.cm` files:** `+0` compiler lines, risks drift between `.cm` struct edits and committed generated codecs. | **Recommend Option A**, gated on the `B-2485` RFC-lite review recorded in [DDD_CQRS_EVENT_SOURCING_ARCHITECTURE_SPEC.md](DDD_CQRS_EVENT_SOURCING_ARCHITECTURE_SPEC.md) §6 `O6`. | Front-end compile time or `docs/spec/CORE_CALCULUS.md` word-cap pressure exceeds budget during `B-2485` -> ship **Option B** emitting identical `Registry[Int, UpcastFn]` `.cm` tables. |

---

## 7. Implementation Backlog Breakdown (Volley Relay Ready)

Every item below is sized **`S`** or **`M`**, touches a **disjoint primary file scope** per wave, adds **`+0` reserved keywords**, and defines **at most 5 testable blocking criteria** (`MACOS: PASS` and `PRE-PUSH: PASS` via `python3 tools/host_lease.py` apply to every code-landing wave).

| Item ID | Title | Size | Primary File Scope | Depends On | Blocking Criteria (`<= 5`, Testable) |
|---|---|---|---|---|---|
| **`DI-01`** | Pattern & Module Polish: `B-2310` non-moving nested `is`, `B-2299` pre-`patlower` visibility/exhaustiveness, `B-865` `mod.Type`, and `static`/byte `match` jump tables | **M** | `prototype/src/patlower.rs`, `prototype/src/resolve.rs`, `prototype/src/pkg.rs`, `prototype/src/parser.rs`, `prototype/src/cgen.rs`, `prototype/tests/pat_mod_polish.rs` | none | **(1)** `r is Err(Outer::Bad(_))` passes on `borrow` (`0` `E0115`) and does not move owned `r` (`0` `E0102`), closing `B-2310`; **(2)** `B-2299` red-team repros emit `E1501` and `E0506` on nested `Pat::Or`/`Pat::Nest`; **(3)** `mod_name.TypeName` resolves across types, literals, destructuring, variants, and `impl`s (`B-865`); **(4)** `static` int/byte `match` arms fold cleanly (`E0505` overflow, `E1408` dup) and emit C `switch` for `>= 3` int arms; **(5)** `complexity_ratchet.py` reports `+0` keywords / `+0` E-codes, and interpreter, MIR, and C agree. |
| **`DI-02`** | Strict Referential Purity: `@pure` attribute & `pure_domain = true` manifest enforcement (`E0301` ambient builtin closure) | **S** | `prototype/src/checker.rs`, `prototype/src/pkg.rs`, `prototype/src/audit.rs`, `prototype/tests/pure_domain.rs` | `DI-01` | **(1)** `@pure` on `fn`/`trait` and `pure_domain = true` in `caiman.toml` reject `print`, `eprint`, `log`, `arg`, `exit`, `raw_input`, `raw_line`, `channel`, `try_recv`, and `cancel` with `E0301`; **(2)** Transitive calls (including `?` `Convert::convert`, `Registry`, and trait/`dyn` methods) to non-pure functions fail with `E0301`; **(3)** In-place `var` value mutation (`evolve(var s: State, ...)`) passes on all 3 engines; **(4)** Layer 0–3 guide corpus (`tools/layer_check.sh`) passes with `0` stderr lines; **(5)** `--audit` lists `@pure` and `pure_domain` verification rows. |
| **`DI-03`** | User-Defined Generic Data & Trait Types (`struct S[T]`, `enum E[T]`, `resource type R[T]`, `trait Tr[T]`, `B-2307` `E0601`) | **M** | `prototype/src/parser.rs`, `prototype/src/types.rs`, `prototype/src/mono.rs`, `prototype/src/cgen.rs`, `prototype/src/cgen_mir.rs`, `prototype/tests/generic_types.rs` | `DI-01` | **(1)** Generic `struct`, `unique type`, `resource type`, `enum`, `unique enum`, `trait`, and `impl` parse, type-check, and monomorphize to ISO C99 names (`0` `$` in emitted C) with identical output across interpreter, MIR, and C; **(2)** Kind `*` check rejects `[F[_]]` with `E0601` (`B-2307`), and coherence enforces `E0602`/`E0603`; **(3)** Post-substitution check enforces `R-OWN-7`–`R-OWN-10` (`E0107`, `E0108`, `E0109`, expansion depth cap `32`); **(4)** Pre-registered `K5-generic-data` matches monomorphic C within `+-0.5%` `instructions:u`; **(5)** Zero leaks under ASan/LSan across generic `resource type` cancel-unwind tests. |
| **`DI-04`** | Open Dynamic Dispatch (`unsealed dyn Trait`, `lane 035` S5): 16-byte C fat pointer, `.rodata` vtables, `unique dyn` destructor unwind, and `mono.rs` devirtualization | **M** | `prototype/src/types.rs`, `prototype/src/mono.rs`, `prototype/src/cgen.rs`, `prototype/src/cgen_mir.rs`, `prototype/src/interp.rs`, `prototype/src/mir_exec.rs`, `prototype/tests/open_dyn.rs` | `DI-03` | **(1)** Cross-package `impl Port for Adapter` coerces to `borrow dyn Port` (`0` heap allocs), counted `dyn Port`, and `unique dyn Port` (16-byte `{ void *data, const vtable *vt }`); **(2)** Object safety (`E0606`), `!Send` (`E0403` unless `trait Port: Send`), and resource/arena refusal (`E0601`/`E0202`) are mutation-tested; **(3)** `unique dyn` runs `vt->drop` on normal exit, `?`, and riverflow cancel unwind (`live_allocs == 0` under ASan/LSan); **(4)** Single-implementor closed worlds devirtualize `100%` of `dyn` calls in `mono.rs` (`K5-devirt-port` within `+-1.0%` of static generic); **(5)** Closed-world `with Suspend` union-frame lowering (`O1=A`) passes 1,000-seed cancel fuzzing (`E1101` on cycles). |
| **`DI-05`** | Zero-Overhead `derive` `EventCodec` & `Upcast[Old, New]` (`B-2485` / `R-DER-4`–`R-DER-6`) | **M** | `prototype/src/types.rs`, `prototype/src/mono.rs`, `prototype/tests/schema_upcast_derive.rs` | `DI-02`, `DI-03` | **(1)** `@schema(version: V, event_type: K, prev: P)` + `derive Encode, Decode` enforces `pod_in` (`E1002` on `Str`/`Classified`/`Bytes`) and contiguous `@pure impl Upcast` chains (`E1002` on missing link); **(2)** Lowers to zero-alloc big-endian functions and static `Registry[Int, UpcastFn]` (`0` reflection); **(3)** 100% wire-compatible with `std/cqrs` `EventEnvelope` and `CMSNAP01` (`0` data migration); **(4)** Malformed/truncated wire slices return `Err(DecodeError)` (`0` panics/UB); **(5)** 10,000-seed `v1 -> v2 -> v3` replay matches native `v3` state across all 3 engines. |
| **`DI-06`** | `std/wire` Runtime-Free Building Blocks: `Pool[T]`, linear `Lease[T]` with `on_unwind` scrub-and-return, and Singleflight non-poisoning `OnceCell[E, T]` | **M** | `std/wire/caiman.toml`, `std/wire/pool.cm`, `std/wire/once_cell.cm`, `STD_WIRE` spec doc, `prototype/tests/wire_std_pkg.rs` | `DI-03` | **(1)** `std/wire` (`layer = 2`, `depends = ["std"]`, `0` foreign C libs) passes `E1504` and carries `// core:` entries; **(2)** `Lease[T]` enforces `R-OWN-7` (`E0107` if unclosed) and runs caller-supplied `reset_fn` before returning slot to `Pool[T]` on both `close()` and riverflow cancellation `on_unwind`; **(3)** `OnceCell[E, T]` hits `<= 6 instructions:u` on `READY` fast path (`K-lazy-app-once`) and coalesces concurrent callers via Singleflight; **(4)** `OnceCell` resets to `UNINIT` (non-poisoning) on `Err(e)` and hands off leadership if the leader riverflow is cancelled mid-`Suspend`; **(5)** 1,000-seed chaos test passes on interpreter, MIR, and C (`live_allocs == 0`). |
| **`DI-07`** | `@wire` / `@wire_root` / `@wire_test` Compile-Time DI Pass (`wirelower.rs`): DAG solver, `E0202` anti-captive-dependency checker, `ReqScope` bitmask `Lazy`, and LIFO `AppScope` | **M** | `prototype/src/wirelower.rs`, `prototype/src/main.rs`, `prototype/src/audit.rs`, `prototype/tests/wire_compile_di.rs` | `DI-02`, `DI-04`, `DI-06` | **(1)** Rejects missing/duplicate providers (`E0601`/`E1402`), eager + `Lazy` cycles (`E1503`), and direct or `transient`-mediated `app -> scoped/pooled` captive dependencies (`E0202`, including `app -> Lazy[AppErr, scoped]`); **(2)** Emits `AppScope` with exact reverse-topological LIFO shutdown on `close()`, `SIGTERM`, and partial-startup `Err`; **(3)** Emits stack/arena `ReqScope` (`allocs_per_op == 0` in `K-wire-reqscope`) where only awakened `Lazy` bitmask slots run LIFO `close()`/`on_unwind`; **(4)** `@wire_test(base: ..., replace: [...])` prunes unused adapter subgraphs and devirtualizes swapped Hexagonal Ports (`0` vtable calls in `--emit-c`); **(5)** 100k-LOC front-end compile-time delta stays `<= +8%` (`K-front-100k-wire`). |
| **`DI-08`** | Dogfood & End-to-End 5-Layer Hexagonal Integration Smoke Suite (`domain` `@pure` + `unsealed dyn` ports + `@wire` + `Lazy` `Lease[PgConn]` + `--seed` verification) | **S** | `prototype/tests/hexagonal_wire_e2e.rs`, `docs/spec/ERROR_CODES.md`, `docs/spec/LANG_AUDIT.md` | `DI-05`, `DI-07` | **(1)** Full 5-layer package tree (`domain` `pure_domain = true` -> `ports` `unsealed trait` -> `application` -> `adapters` -> `app` `@wire_root`) passes `--emit-contexts`, `E1504`, `E0706`, and `--audit`; **(2)** Early-reject requests (auth/validation `Err`) execute `0` `Pool` acquisitions and `0` `close()` calls; **(3)** Successful and mid-flight-cancelled requests unwind all awakened `scoped`/`pooled` resources in exact LIFO order (`live_allocs == 0`); **(4)** `@wire_test` runs 10,000 `--seed` iterations in memory with bit-identical state across interpreter, MIR, and C; **(5)** Complexity ratchet (`tools/complexity_ratchet.py`) passes with `+0` reserved keywords and `+0` contextual words. |
