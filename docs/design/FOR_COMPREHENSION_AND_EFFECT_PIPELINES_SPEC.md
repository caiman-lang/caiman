# For-Comprehensions and Zero-Cost Monadic Effect Pipelines

Status: draft
Area: language
Covers: prototype/src/parser.rs, prototype/src/lexer.rs, prototype/src/types.rs, prototype/src/checker.rs, prototype/src/patlower.rs, prototype/src/templower.rs, prototype/src/mir_hir.rs, prototype/src/mir_lower.rs, prototype/src/mir_verify.rs, prototype/src/cgen_mir.rs, prototype/src/main.rs, GRAMMAR.ebnf, docs/spec/CORE_CALCULUS.md, docs/spec/ERROR_CODES.md, tools/complexity_ratchet.py

---

## 1. Context, Core Identity Feature #4, `B-614` Prerequisite, and Simplicity Doctrine

This specification defines `for`-comprehensions and zero-cost monadic/applicative effect pipelines for Caiman (**Core Identity Feature #4**, `DECISIONS.md` 103.24 and 103.26). Its goal is to give Caiman Scala/Haskell-style sequential (`for { ... } yield`) and error-accumulating (`par { ... }`) pipelines while preserving Go/Rust runtime costs: **zero heap boxing, zero vtables, zero tracing GC, and zero higher-kinded types (HKT)**.

All implementation milestones (`FOR-1..FOR-6`) sit downstream of **`B-614`** (`DECISIONS.md` 118.71), which flips default function parameter modes from owned/move to `read` (`borrow`) via `normalise_modes`. Under `B-614`, pipeline helpers read `Bytes`, `Vec[T]`, `Db`, and `TlsSession` parameters without boilerplate `borrow` annotations at every step, while explicit `var` (mutate in place) and `own` (consume) mark side effects and ownership transfers.

### 1.1 Glossary for Non-Compiler Readers (`START_HERE.md` §4)

- **Monomorphic desugaring:** Rewriting `for { ... } yield ...` inside the compiler directly into ordinary `try`/`?`, `match`, or `while` statements for a fixed list of known types (`Result`, `Option`, `Iter`/`Vec`/`Bytes`, `Validated`), instead of passing hidden callback functions.
- **Higher-kinded types (HKT, written `F[_]` in Scala/Haskell):** A type parameter that stands for a container itself (like `F` meaning "either `Option` or `Result`"). Caiman forbids HKT (`R-TRT-7`, `E0601` / `E0607` in [ERROR_CODES.md](../spec/ERROR_CODES.md)) to keep type checking and error messages simple.
- **CFG (Control-Flow Graph):** The compiler's internal map of basic blocks (straight-line instructions) connected by jumps (`Switch`, `Branch`, `Goto`, `Return`). Fewer blocks and zero extra `Goto` jumps mean the generated C code matches hand-written `?` or `while` loops.
- **Applicative validation (`par { ... }`):** Running independent checks one after another without stopping on the first failure, collecting all failures into one list of errors (`Validated[E, T]`) instead of short-circuiting like `Result`.
- **Niche pointer:** A C optimization (`cgen_mir.rs:5069-5078`) where `Option[Ptr]` stores `None` as `NULL` and `Some(p)` as `p`, using zero extra tag bytes.
- **Coroutine frame (`self.sm`) vs. stack locals (`!self.sm`):** Functions without `Suspend` keep locals on the C call stack (`!self.sm`); `unique` values needing unwind cleanup in plain functions use a stack `<cn>_pframe` struct (`cgen_mir.rs:3372-3385`). Functions that `Suspend` (such as channel `send`/`recv` or `Net` I/O) place locals in a heap-allocated state-machine frame (`rt_fhdr`, `self.sm == true`) so the riverflow can pause and resume.

### 1.2 Hard Constraints from [SIMPLICITY_DOCTRINE.md](SIMPLICITY_DOCTRINE.md) and [CORE_CALCULUS.md](../spec/CORE_CALCULUS.md)

1. **No HKT (`R-TRT-7`):** No `trait Monad[F[_]]` or `trait Applicative[F[_]]`. Comprehensions operate over a closed, compiler-known carrier family: `Result[E, T]`, `Option[T]`, `Iter[T]` (`0..n`, `Vec[T]`, `Bytes`), and `Validated[E, T]`.
2. **No closures, no vtables, no heap boxing:** Caiman has no closure objects in MIR (`mir.rs:237` requires a static callee `String` on `Terminator::Call`). Lowering never generates `flat_map`/`map` closures or `dyn Trait` boxes.
3. **One line means what it says:** Sequential short-circuiting (`<-`) and independent error accumulation (`par { ... }`) are syntactically distinct; `par` never silently reorders side effects or hides allocations.
4. **Child sentence:** *"A `for` block runs steps in order, stops on the first failure, and `yield`s the result; `par` inside it checks independent steps together and collects every error."*
5. **Layer placement:** `for { ... } yield` over `Result`, `Option`, `Validated`, and `with <-` belongs to **Layer 4** (`SIMPLICITY_DOCTRINE.md` §5); `for i in a..b { ... }` remains the **Layer 3** imperative loop. Lower layers (`L0..L3`) gain zero new vocabulary.

---

## 2. Exact Surface Syntax, LL(k)/Pratt Grammar, and `tools/complexity_ratchet.py` Evaluation

### 2.1 Canonical Surface Forms

Sequential monadic pipeline (`Result[E, T]`, `Option[T]`, or `Iter[T]`):

```caiman
for {
    with res <- open(path);
    v        <- step1(res);
    w        <- step2(res, v);
    let diff  = pure_fn(v, w);
    if guard(diff);
    _        <- commit(res)
} yield out(v, w, diff)
```

Applicative validation block inside `for` (`Validated[E, T]` or bridged into `Result`):

```caiman
for {
    _ <- ensure(vb_len(row) == 4, RowErr::BadFieldCount);
    par {
        acct  <- parse_acct(vb_get(row, 0));
        ts_ms <- ok_or_row(csv_ts(vb_get(row, 1)), RowErr::BadTimestamp);
        cents <- parse_cents(vb_get(row, 2));
        cidx  <- parse_country(names, vb_get(row, 3))
    }
} yield TxRow { account: acct, ts_ms: ts_ms, cents: cents, country_idx: cidx }
```

### 2.2 EBNF Specification (`GRAMMAR.ebnf` Integration)

Because `for { ... } yield out` ends with an `Expr` (not a `Block`), it is a `Primary` expression (`prototype/src/parser.rs:2662`), not `BlockLike` (`GRAMMAR.ebnf:203`).

```ebnf
ForComp   = "for" , "{" , ForClause , { ";" , ForClause } , [ ";" ] , "}" , "yield" , Expr ;
ForClause = Pattern , [ ":" , Type ] , "<-" , Expr
          | "with" , Ident , [ ":" , Type ] , "<-" , Expr
          | "let" , Pattern , [ ":" , Type ] , "=" , Expr
          | "if" , Expr
          | "par" , "{" , ParArm , { ";" , ParArm } , [ ";" ] , "}" ;
ParArm    = Pattern , [ ":" , Type ] , "<-" , Expr ;
```

*(Productions delta: `+3` named rules (`ForComp`, `ForClause`, `ParArm`) over the `127` baseline, or `+2` if `ParArm` is inlined into `ForClause`. See Section 2.4 for owner decision `O1` on `yield` vs `=>` and `O1b` on `par`.)*

### 2.3 Exact LL(k) and Pratt Disambiguation Proof

1. **Entry dispatch at `for` — strictly LL(2):**
   - `for` is in `KEYWORDS` (`parser.rs:619-623`).
   - `peek(1) == Tok::LBrace` (`for { ... }`) dispatches to `parse_for_comp()` inside `primary_inner()` (`parser.rs:2662`).
   - `peek(1) == Tok::Ident` (existing `for i in a..b { ... }` at `parser.rs:2244` and `B-2355` `for x in xs { ... }`) never starts with `Tok::LBrace`. Even under `GRAMMAR.ebnf:232` (`for Pattern in ...`), `Pattern` (`GRAMMAR.ebnf:171-180`) starts with `_`, literal, `Ident`, or `(`, never `{`.
   - **Superseding `B-2355` `FC-b`:** To uphold `SIMPLICITY_DOCTRINE.md` §1 ("one obvious way, no second spelling"), `FOR-4` **supersedes** `P6B_CLOSURES_EFFECTS_DESIGN.md` §8's `FC-b` expression syntax (`for x in xs if p => e`). `for x in src { ... }` remains solely the imperative loop statement; `for { x <- src; if p } yield e` is the single comprehension expression (open decision `O6`).
2. **No `StructLit` or `{ ... }` collision inside `for` clauses:**
   - `for` is in `KEYWORDS` and handled before `Upper { ... }` (`StructLit`, `parser.rs:2859`).
   - Nested `{ ... }` blocks and `StructLit` inside clause RHSs balance their own braces inside `primary_inner()`.
   - In `if guard(diff)`, unlike `IfExpr` (`if cond { ... }`), the guard parser invokes `self.expr()` and stops at `;` or `}`. `StructLit` only fires on LL(3) `UpperIdent LBrace Ident Colon` (`parser.rs:2841-2843`), so `if flag }` cleanly stops at `flag` and closes `for { ... }`.
3. **Clause head disambiguation inside `for { ... }` — LL(1) / LL(2):**
   - `with`: `KEYWORDS` (`parser.rs:620`), LL(1) -> `with Ident [: Type] <- Expr`.
   - `let`: `KEYWORDS` (`parser.rs:620`), LL(1) -> `let Pattern [: Type] = Expr`.
   - `if`: `KEYWORDS` (`parser.rs:620`), LL(1) -> `if Expr`.
   - `par`: positional/contextual head inside `for { ... }` when `peek(0) == Ident("par") && peek(1) == LBrace` (LL(2)), or reserved keyword (see `O1b`).
   - `Pattern [: Type] <- Expr`: parses `self.pattern()`, optional `: ty()` (LL(1) on `Tok::Colon`), then requires `<-`. Bare expressions without `_ <-` are rejected (`expected '<-' after pattern`), preventing `a < -1` expression/bind backtracking.
4. **Why `let pat = expr` is mandatory instead of bare `diff = pure_fn(v, w)` (`O3`):**
   - In Caiman (`parser.rs:2330-2354`), `name = expr;` parses as `Stmt::SetVar` (reassignment of an existing `var`, emitting `E1402` if undeclared or `E0112` on a `let`).
   - Allowing bare `total = total + 1;` inside `for { ... }` to mean immutable shadowing would silently change `total = total + 1;` from mutating an outer `var total` to creating a new local, violating "a line means what it says". Requiring `let diff = pure_fn(v, w);` keeps `SetVar` unambiguous and matches Caiman's `let` algebra.
5. **Mandatory `yield <expr>` vs. `yield()` riverflow builtin (`O1`):**
   - `yield()` is an existing `Suspend` builtin (`checker.rs:51`), lexed as `Tok::Ident("yield")` and parsed as `ExprKind::Call` (`parser.rs:2838`).
   - Making `yield <expr>` **mandatory** immediately after `}` makes collision with `yield();` **impossible**:
     - Inside `for { ... }` (e.g., `v <- yield()`), inside `if` guards, and inside the yielded expression itself (`for { v <- s() } yield yield()`), `yield` remains an ordinary `Ident`.
     - If `yield` were *optional* on `for { ... }`, then `for { _ <- step1(); }\nyield();` would greedily consume `yield` from the next statement and fail on `()`. Mandatory `yield` eliminates this ambiguity completely.
   - **Statement termination & Pratt precedence:** Because `for { ... } yield out` ends with an arbitrary `Expr`, in statement position it requires `;` (or sits as a block's tail expression) and does not set `stmt_block_end` (`parser.rs:2657`). `yield out` is greedy to the right (`for { v <- s() } yield v + 1` = `for { v <- s() } yield (v + 1)`), so `.len()` or `?` on the comprehension result requires parentheses: `(for { v <- s() } yield v)?`.
6. **Lexing `<-` vs. `a<-1` (`lexer.rs`, verified `41` `Tok` variants, `O2`):**
   - Direct inspection of `prototype/src/lexer.rs:4-57` confirms `Tok` currently defines **41 variants** (`40` token kinds: `Ident`, `Int`, `Float`, `Str`, `LParen`..`At`, plus `Eof`).
   - Today, `lexer.rs:282-284` matches `<=` (`Le`), `<<` (`Shl`), and falls back to `('<', _) => (Tok::Lt, 1)`. Thus unspaced `a<-1` lexes as `[Ident("a"), Lt, Minus, Int(1)]` (`a < (-1)`).
   - Adding `('<', Some('-')) => (Tok::LeftArrow, 2)` raises `Tok` to `42` and silently breaks valid `a<-1` / `x<-y` comparisons everywhere. Alternatively, recognizing adjacent `Tok::Lt` + `Tok::Minus` (`lt.end == minus.start`) **only** after a `for`/`par` clause pattern in `parser.rs` keeps `Tok` at `41` and preserves `a<-1` everywhere (including inside `if a<-1`). See `O2`.
7. **Pattern grammar alignment (`parser.rs:2426-2465` vs `GRAMMAR.ebnf:171-180`):**
   - `self.pattern()` (`parser.rs:2426`) accepts `_` (`Pat::Wild`), lowercase bindings (`Pat::Bind`), and variants (`Ok(v)`, `Some(x)`, `Res::Ok(v)` including nested `slot_pattern`s). Top-level literals (`1 <- xs`) are excluded.
   - **Gap:** `pattern()` does not yet accept struct patterns (`Pair { a, b }`), which are special-cased in `block_inner()` (`parser.rs:2162`). `FOR-1` either adds `Pat::Fields` on `UpperIdent LBrace` lookahead or documents struct-pattern support as `FOR-1` scope alongside `GRAMMAR.ebnf:176`.
   - **`or`-pattern limit:** `patlower::expand_or` duplicates the remainder of the block per `|` alternative (`MAX_COPIES = 256`, `patlower.rs:26`); deep `|` chains across multiple `for` steps hit that cap deterministically.

### 2.4 Quantitative Evaluation Against `tools/complexity_ratchet.py`

Measured baseline from `tools/layers/complexity_counts.tsv` and `tools/complexity_ratchet.py:25-41`:

| Ratchet Metric | Current Baseline | Hard Cap | Proposed `for { ... } yield` + `par` Delta | Ratchet & Policy Verdict |
|---|---:|---:|---|---|
| `reserved_keywords` | **30** | **35** | **+0** (stays `30`) if `yield` & `par` are positional; **+1** (`31/35`) if `par` is reserved | Never reserve `yield` (breaks `yield()` builtin). |
| `contextual_words` | **13** | **10** (OVER BUDGET) | **+0** if positional in `parser.rs` (like `not`, `each`, `check`) or if `=>` replaces `yield`; **FAIL (+1/+2)** if added to `contextual_words.txt` | **Debt lock (`complexity_counts.tsv:6`):** `contextual_words.txt` may not grow above `13`. Adding `yield` and `par` via `is_kw` without `=>` requires an explicit `DECISIONS` ruling (`O1`, `O1b`). |
| `grammar_productions` | **127** | `-` (none) | **+2 to +3** (`129` or `130`) | Requires updating `tools/layers/complexity_counts.tsv` in a commit citing a `decision X.Y` id (`complexity_ratchet.py:92`). |
| `error_codes` | **99** | **120** | **+0** (stays `99`) | Every comprehension failure reuses existing codes in [ERROR_CODES.md](../spec/ERROR_CODES.md) (Section 3.6). |
| `warning_codes` | **15** | **40** | **+0** (stays `15`) | No new `W`-codes needed. |
| `directive_words` | **1** | `-` (none) | **+0** (stays `1`) | Only `"import"`. |
| `Tok` variants (`lexer.rs`) | **41** | `-` (untracked by ratchet) | **+0** (adjacent `Lt`+`Minus`) or **+1** (`Tok::LeftArrow`) | `O2` chooses between preserving `a<-1` (`+0`) vs dedicated token (`+1`). |

---

## 3. Typed Desugaring Contract Over Closed Monomorphized Constructors (`+0` New Error Codes)

### 3.1 Pass Ordering and Why Comprehension Lowering Must Preceding `templower` and `mono`

In `prototype/src/main.rs:214-243`, the typed front-end pipeline executes in this exact order:

1. `front_end_checks` (`main.rs:215`): `resolve`, `patlower`, `checker::check`, `types::check_infer`, `pkg::typed_checks`.
2. `templower::normal_form` (`main.rs:218`): hoists read-position temporary bases into `let tmp#N = <base>;` and re-checks (`L580` / `R-TMP-4..6`).
3. `patlower::unmark` (`main.rs:220`).
4. `mono::monomorphize` (`main.rs:228`): lowers registries, `dyn`, and generic function instances.
5. **Second-pass recheck** (`main.rs:232-240`): re-runs `checker::check` + `types::check_infer` on monomorphized instances (`if stats.total > 0` today; must also run whenever any `ForComp` was lowered).
6. `lower::lower_is` (`main.rs:242`): lowers `x is p` to `match`.

**Placement rule:** `ForComp` is type-checked directly by `checker.rs` and `types.rs` (collecting exact carrier kind, `Convert` sites, and `with` resource scopes), and **desugared to plain AST (`TryBlock`, `Try`, `With`, `Match`, `While`, `Let`, `Var`) before `templower::normal_form` (`main.rs:218`)** — **NOT** in `lower::lower_is` (`main.rs:242`). Reasons:
- `templower::normal_form` relies on stable AST facts (`&temps`) and re-checks the rewritten AST (`L580`); running comprehension lowering first ensures `tmp#N` temporaries and `user: true` intermediate `let` bindings are verified under `R-TMP-4..6` and `E0119`.
- `mono::monomorphize` specializes generic calls inside the lowered `Try`/`Match`/`While` AST and triggers the mandatory second-pass `checker` + `types` audit on concrete types (`E0107`, `E0403`, `E0408`).

### 3.2 `Result[E, T]` Comprehensions (`TryBlock` + `ExprKind::Try` + `ExprKind::With`)

**Carrier detection & constraints:**
- The first generator determines the carrier family (`Result`, `Option`, `Iter`, or `Validated`). Mixing carriers inside one `for` (e.g., an `Option[T]` step inside a `Result` comprehension) is rejected with **`E1401`**; users bridge explicitly with `ok_or(opt, err)`.
- `E_out` must satisfy `is_error(E_out)` (`R-RES-1`, **`E0501`**).
- Resulting `Result[E_out, T_out]` is must-use (`R-RES-4`, **`E0504`** if discarded or unused `let`).
- **Bare `if guard` is rejected (`E1401`):** `Result[E, T]` has no neutral empty error value. Guards use `ensure(cond, err)` (returns `Result[E, Unit]`) or an explicit `if cond { Ok(()) } else { Err(err) }`.
- **Refutable generator patterns (`Some(x)` / `Ok(x)` / `Enum::V(x)`):** Rejected unless exhaustive (`E1407`), or for `Enum` payloads if non-exhaustive.

**Soundness-critical desugaring (`TryBlock` + `Try` `?`, closing Critic Holes H1, H2, H3):**
A `Result` comprehension MUST NOT desugar `<-` steps to nested `match ... { Err(e) => Err(convert(e)), ... }` inside `with`. Doing so causes two silent soundness defects in the prototype compiler:
1. **Violation of `R-OWN-12` (`H1`):** When an inner `match` returns `Err(e)` as the normal tail of `with tx = ... { ... }`, `mir_lower.rs:2134` emits `WithClose { keep: None }`. In `cgen_mir.rs:4228-4284`, a failing `tx.close()` overwrites the step's `Err(e)`.
2. **Bypass of `R-SND-8` `E0408` (`H3`):** `calls_in_expr` (`types.rs:13041-13072`) inspects `Convert` idempotency **only** on `ExprKind::Try` and `ExprKind::With`, not on `ExprKind::Call { name: "convert" }` (`types.rs:13004`).

Therefore, every `Result` comprehension lowers inside an internal `ExprKind::TryBlock` scope (`try { ... }` mechanism, `types.rs:7005`, `mir_lower.rs:1119-1127`, retained internally in `FOR-2` even if surface `try { }` is on `SIMPLICITY_DOCTRINE.md` §6's cut list) with `ExprKind::Try` (`?`) and `ExprKind::With`:

```caiman
// Source:
for {
    with tx <- open_tx();
    v       <- step1(tx);
    let d    = pure_fn(v);
    _       <- ensure(d > 0, AppErr::Bad)
} yield out(v, d)

// Lowered AST (before templower / mono):
try {
    let __r0 = open_tx()?;
    with tx = __r0 {
        let v = step1(tx)?;
        let d = pure_fn(v);
        let _ = ensure(d > 0, AppErr::Bad)?;
        Ok(out(v, d))
    }
}
```
*(When the `for` expression is the tail of a `Result`-returning function, `mir_lower.rs` can omit the outer `try_exit` wrapper or optimize `try_result` returns directly; see Section 4.1.)*

**Exact invariants achieved by `TryBlock` + `?` + `With`:**
- **First-`Err` preservation (`R-OWN-12`):** When `step1(tx)?` fails, `mir_lower::try_expr` routes through `leave_with_err` -> `with_drops` (`mir_lower.rs:1121, 1135-1143`), emitting `Rvalue::WithClose { local, keep: None }` in reverse LIFO order and discarding `tx.close()` errors so `step1`'s `Err` wins.
- **No `Result` caller leak (`H2`):** Even inside `pub fn main()` (non-`Result`) or `fn caller(): Result[OtherE, _]`, `with tx <- open_tx()` binds to the comprehension's own `try_stack` entry (`types.rs:7009`), never escaping into the caller.
- **`with <-` carrier lock:** `FOR-2` explicitly checks `for_carrier == Result` on every `with pat <- expr` clause, emitting **`E0502`** on `Option`/`Iter`/`Validated` **even when the enclosing function returns `Result`** (closing fail-open bug `H2b` where `types.rs:7076` saw `cur_is_result == true`).
- **`Convert` + `E0408`:** Every `<-` step uses `ExprKind::Try`, triggering `Convert[E_step, E_out]` (`E0503`), region escape (`E0202`), resource leak (`E0107`), and `idempotent` `Convert` verification (`E0408`) automatically.
- **Named `user: true` bindings (`E0119` / `L580`):** Every step binds a `user: true` `let` local (`__r0`, `v`), avoiding unnamed owned temporaries live across later `Suspend` steps (`mir_verify.rs:668-730`).

### 3.3 `Option[T]` Comprehensions (`Some` / `None` + `if` Guards)

**Typing and rules:**
- Every generator must yield `Option[T_i]`; mixing with `Result` emits **`E1401`**.
- **`with pat <- expr` is forbidden (`E0502`):** `Option` cannot propagate a resource's `close()` `Err`.
- **User-written `?` inside an `Option` comprehension stays `E0502`** (`R-RES-2`); `?` remains `Result`-only in user syntax (`O5`). Internally, `ForComp` over `Option` lowers via `ExprKind::Match` (or an internal `try_expr` `Option` extension in `FOR-2` for 3-block/step parity; see Section 4.2).
- **`if cond` guards are supported:** `false` short-circuits the remainder of the comprehension to `None`.
- **`if` guards containing `is` lower to `match` (bypassing `B-2310`):** Because `patlower::is_chain` (`patlower.rs:449-490`) synthesizes a `p#N` binder on nested `is` patterns like `x is Outer::A(Inner::K(_))` and `types.rs:12168` treats `p#N` as a moving binder (`B-2310`), comprehension lowering lowers `if cond` guards containing `is` directly to `match` (never `ExprKind::Is`), avoiding spurious `E0102`/`E0115`/`E0110` errors. Refutable generator patterns (`Outer::A(v) <- opt`) likewise lower to `match scrut { Some(Outer::A(v)) => ..., _ => None }`.
- **Resource & arena invariants:**
  - Dropping an open `Resource` or `Channel` end via a refutable generator `_` or an `if` guard's `None` branch emits **`E0107`** (`discard_check`, `one_branch_closes`).
  - `Option[unique@a]` construction (`yield bytes_new_in(a, n)`) emits **`E0202`** (`types.rs:10776-10784`), whereas `Option[Counted@a]` stays valid inside `arena a`. This differs from `Result[E, unique@a]`, which is permitted inside `arena a` (`types.rs:10747-10761`).

### 3.4 `Iter[T]` Comprehensions (`0..n`, `Vec[T]`, `Bytes` — Closure-Free `while` Fusion)

**Scope and sources in v1:**
- Valid sources: integer half-open range `a..b`, `Vec[T]`, and `Bytes` (yielding `Int` bytes, matching `bytes_get`). `Map` and `Seq` are not in `prototype/src/` yet and await generic traits / `035` std collections.
- **No storable `Iter` value (`P6B` `I3` / `RN-8`):** `for { x <- src; if p } yield e` fuses directly into a `while` loop (`AstStmt::While`). Because Caiman has no lazy iterator structs or closures in v1, an `Iter` comprehension **must** be consumed directly or materialized into `Vec[Out]` (e.g., `let out: Vec[Out] = for { ... } yield e;` or `.collect()` once library consumers land).
- **Materialization rules (`Vec[Out]`):**
  - Initializing `var __acc: Vec[Out] = vec_new();` allocates `0` bytes when empty (`cgen_mir.rs:4933-4934`) and `1` heap buffer on first `vec_push` (visible in `--emit-allocs`).
  - Enforces Stage-A `Vec` element constraint **`E0111`** (`pod_elem` at `types.rs:9142-9162`: `Int`, `Float`, `Bool`, widths, direct `Str`, or scalar-only non-unique ADTs). Non-POD `Out` (e.g., `Bytes`, `Result`, `Option`, `struct` with `Str`) is rejected with `E0111` until Stage-B `Vec`.
- **Loop soundness & control flow:**
  - `if cond` guards lower to `if !cond { i = i + 1; continue; }` (or wrapped body `if cond { ... }`).
  - User-written `break` or `continue` inside `for { ... } yield` targeting the synthetic `while` loop is rejected with **`E1405` / `E1411`**, preventing silent capture of an outer loop's `break`.
  - Iterating over `Vec[T]` or `Bytes` lends the source root across the synthetic `while` loop (`R-VAR-4`, **`E0118`** if mutated or moved inside the comprehension body).
  - Moving an outer `unique` variable inside the comprehension body triggers **`E0114`** (`R-LOP-3` in `while_stmt`, `types.rs:7708`).
  - `with pat <- ...` is rejected with **`E0502`**.

### 3.5 `Validated[E, T]` and `par { ... }` (Zero-Happy-Path-Alloc Applicative Accumulation)

**Why `Validated[E, T]` is a builtin carrier (not `Result[Vec[E], T]`):**
- `Result[Vec[E], T]` is **always rejected with `E0501`** because `Ck::is_error` returns `false` for `Ty::Vec(_)` (`types.rs:2837`), and `impl Error for Vec[E]` cannot be parsed (`parser.rs:1767`).
- `Validated[E, T]` is added as a builtin monomorphic carrier (`Ty::Validated(Box<Ty>, Box<Ty>)`) with constructors `Valid(T)` (tag `0`) and `Invalid(Vec[E])` (tag `1`), plus `to_result(v: Validated[E, T]): Result[Vec[E], T]` / explicit conversion helpers.

**`par { ... }` lowering and soundness invariants (`H4`, Challenger `C7`):**
1. **Zero-allocation happy path (`cgen_mir.rs:4933-4934`):**
   - Lowering initializes `var _errs: Vec[E_acc] = vec_new();`.
   - Unlike `var _errs: Option[Vec[E_acc]] = None;` (which fails `var_decl` with **`E0111`** at `types.rs:7633` and would trigger `E0119` across `Suspend`), `var _errs: Vec[E_acc] = vec_new()` is `E0111`-clean (`is_bytes_owned`), `user: true` (`E0119`-safe), and emits `{dn}.data = NULL; {dn}.len = 0; {dn}.cap = 0;` in C — **zero heap allocations when every `par` arm succeeds**.
2. **Stage-A `Vec[E_acc]` `E0111` bound (Critical):**
   - Because `Invalid` stores `Vec[E_acc]`, `E_acc` MUST satisfy `pod_elem` (`types.rs:9142-9162`): `Int`, `Float`, `Bool`, widths, top-level `Str`, or non-generic, non-unique ADTs of scalars (payload-free enums like `RowErr`, `PayFieldErr`, `SqlError`, or scalar-only structs).
   - **Limitation:** Error enums/structs with `Str` fields, `Bytes`, `Option`, `Result`, or `unique` fields trigger **`E0111`** in Stage A, and `impl Convert[Vec[E_acc], OuterErr]` cannot be parsed (`parser.rs:1671`) without widening `Convert` or using a helper (`O4`).
3. **Lexical independence (`E1402` / `E0118`):**
   - No arm RHS in `par { p1 <- e1; p2 <- e2; ... }` may reference any binder introduced by an earlier arm in the same `par` block (`E1402`).
   - Independent arms execute in deterministic lexical order (`G8` reproducibility) and still observe `E0118` if one arm mutates a `var` borrowed by another.
4. **No `Resource` and no `with <-` inside `par` (`E0107` / `E0115`):**
   - If arm 1 returns `Ok(File)` and arm 2 returns `Err(e2)`, `File` cannot be dropped without discarding `close()`'s `IoError` (`R-OWN-7`). Therefore any `Resource` result or `with <-` inside `par` is rejected (`E0107` / `E0115`).
   - `unique` memory values (`Bytes`, `Vec`, `unique type`, `Classified[Str]`) **are** allowed: if a later arm fails, MIR `Drop` frees the earlier arms' `Ok` values cleanly.
5. **`Suspend` & `Option[T_i]` `E0119`/`E0202`/`E0120`/`E0105` trap (`C7`):**
   - Wrapping arm results in `Option[T_i]` (`Some(v)`) hits **`E0119`** if `!user` across a later suspending arm, **`E0202`** on `Some(unique@a)`, **`E0120`** on `Option[Channel]`, and **`E0105`** on `borrow`.
   - **Solution (`FOR-5`):** Lower `par { x1 <- e1; ...; xk <- ek }` directly in `mir_lower.rs` using `user: true` step-result locals `_r1.._rk` (unwrapped only after `vec_len(_errs) == 0`, with `Drop` guarded by `_errs` / `Switch` state), **OR** forbid `Suspend` inside `par` in v1 (`E0119`, directing concurrent tasks to `spawn`/`join`).
6. **`Convert` idempotency (`E0408`):**
   - `FOR-5` explicitly audits `Convert[E_i, E_acc]` on every `par` arm inside `calls_in_expr` (`types.rs:13041`) so `idempotent fn` never misses a non-idempotent error conversion (`R-SND-8`).
7. **Compiler Surface Checklist for `Ty::Validated` (~15 recursive type walkers):**
   Adding `Ty::Validated(Box<Ty>, Box<Ty>)` requires updating every recursive `Ty::Result` / `"Result"` walker so `Validated` never leaks resources, arenas, `Classified` values, `Raw` bytes, or `Handle`s:
   - **`prototype/src/types.rs`:** `subst_ty` (`:264`), `unsolved_ty` (`:1853`), `contains_var` / `zonk` / `bind` (`:2196, :2448`), `widen` / `widen_to` (`:2620, :3302`), `unify` (`:2690`), `show` (`:2807`), `is_error` (`:2837`), `conv` (`:2989`), `unique_field` (`:3112`), `check_region_fit` (`:3255`), `regions_in` (`:3415`), `handle_in_ty` (`:3462`), `plain` (`:7291`), `holds_chan_end` (`:7317`), `owning_result` (`:7355`), `names_raw` / `holds_join_handle` (`:7417, :7443`), `holds_shared_cell` (`:7506`), `holds_resource` (`:7562`), `owned_part` (`:7606`), `enum_of` (`:8084, :12287`), `vec_site_in` (`:8705`), `holds_arena_in` / `holds_cell_in` / `holds_handle_in` / `holds_unique_in` (`:11394..11461`), `holds_wrapper_in` / `not_loggable` (`:11720, :11754` — blocks `print`/`log` of `Classified` inside `Validated`).
   - **`prototype/src/mir_hir.rs`, `mir_verify.rs`, `cgen_mir.rs`:** `has_hole` (`mir_hir.rs:156`), `class_of_type` (`mir_hir.rs:228`), `payload_types` (`mir_hir.rs:399`), `movable` / `owned_part` / `held_owned` (`mir_verify.rs:326..394`), `Ty::Validated` layout & tag emission (`cgen_mir.rs:650`).

### 3.6 Complete `+0` New Error Code Reuse Table ([ERROR_CODES.md](../spec/ERROR_CODES.md))

| Comprehension Failure Mode | Applicable Carriers | Existing Code | Rule | Exact Diagnostic Mechanism |
|---|---|---|---|---|
| Unsupported carrier, mixed carriers (`Option` + `Result`), bare `if` guard on `Result`/`Validated`, `Vec` sink (`print`/`==`), `Classified` ordering | All | **`E1401`** | `R-TYP-1` | Type mismatch in `ForComp` header/step/tail. |
| Unresolved name, unknown variant, `par` arm referencing earlier `par` binder | All | **`E1402`** | `R-TYP-2` | Standard `resolve` / `types.rs` scope check (`par` checks each arm RHS in outer scope). |
| Wrong payload arity or duplicate pattern binder | All | **`E1403`** | `R-TYP-3`, `R-TYP-4` | Lowered `match` arm / `let` pattern check. |
| Pattern does not match payload type, or `or`-pattern binder slot mismatch | All | **`E1406`** | `R-MAT-1` | Lowered `match` arm check (`patlower.rs`). |
| Refutable generator pattern without empty carrier (`Result`/`Validated`) | `Result`, `Validated` | **`E1407`** | `R-MAT-2` | Non-exhaustive `match` arm check. |
| Bare uppercase pattern on unknown enum / wrong variant / lookalike lowercase name | All | **`E1412` / `E1413` / `E1416`** | `R-MAT-5` | Lowered `match` arm check. |
| `break` / `continue` inside `for { ... } yield` targeting synthetic `while` | `Iter` (all `for` comps) | **`E1405` / `E1411`** | `R-LOP-2`, `R-LOP-4` | Comprehension boundary resets active loop context (`loops`). |
| `E` does not `impl Error` | `Result`, `Validated` | **`E0501`** | `R-RES-1` | `is_error(E)` enforced at comprehension exit / `Valid`/`Err`. |
| `with <-` or `?` used in `Option`/`Iter`/`Validated` (even in a `Result`-returning fn) | `Option`, `Iter`, `Validated` | **`E0502`** | `R-RES-2`, `R-OWN-12` | Explicit `for_carrier == Result` guard in `FOR-2`. |
| Step `E_step` lacks `impl Convert[E_step, E_out]` | `Result`, `Validated` | **`E0503`** | `R-RES-3`, `R-OWN-12` | `ExprKind::Try` / `ExprKind::With` / `par` `Convert` lookup. |
| Unconsumed `Result` or `Validated` comprehension | `Result`, `Validated` | **`E0504`** | `R-RES-4` | Unused `Result`/`Validated` in `Stmt::Expr` or `let`. |
| `borrow` inside `Option`/`Result`/`Validated` | `Option`, `Result`, `Validated` | **`E0105`** | `R-OWN-5` | Enforced on carrier construction (`yield`). |
| Borrow of comprehension local or `tmp#N` escapes via `yield` | All | **`E0104`** | `R-OWN-3`, `R-OWN-4`, `R-TMP-4` | `check_binder_borrow` / block exit / `templower` re-check. |
| Non-`plain`, non-`owning_result` container (`borrow Option[T]`), or `Resource` inside `par` | `Option`, `Result`, `Validated` | **`E0115`** | `R-MAT-3` | `match_expr` scrutinee check / `par` check. |
| Take-out from unique `Option`/`Result` struct field (`s.opt <- ...`) | `Option`, `Result` | **`E0110`** | `R-OWN-11` | `match_expr` / `try_expr` `from_field` check. |
| Use-after-move across steps (`E0102`), or outer `unique` moved inside `Iter` (`E0114`) | All (`E0114` on `Iter`) | **`E0102` / `E0114`** | `R-OWN-2`, `R-LOP-3` | Standard move tracker + `while_stmt`. |
| Unclosed `Resource` (`r <- open()` without `with`), `Resource` dropped by `if` guard/`_`, or `Resource` in `par` | All | **`E0107`** | `R-OWN-7`, `R-MAT-3` | `check_leaks`, `one_path_closes`, `discard_check`. |
| Nested `Option[Option[Resource]]` / `Result[_, Option[Channel]]` | `Option`, `Result`, `Validated` | **`E0120`** | `R-MAT-3` | `nested_holder_error` / `conv`. |
| Stage-A non-POD `Vec[Out]` materialization (`Iter`) or non-POD `E_acc` (`Validated`) | `Iter`, `Validated` | **`E0111`** | `R-VAR-1` | `vec_elem_check` (`pod_elem`). |
| Source root mutated while lent (`Iter`), or `par` aliasing violation | All | **`E0118`** | `R-VAR-4` | `while` root lending / `par` borrow checks. |
| Unnamed owned temporary held across later `Suspend` step | All | **`E0119`** | `R-CAN-1` | `expr_hold` + `mir_verify::ownership` suspend backstop. |
| `T@a` or `Some(unique@a)` escapes arena `a` | All | **`E0202`** | `R-REG-2` | `arena_block`, `try_expr`, `Some`, `Valid`. |
| Missing effect (`Net`, `Disk`, `Clock`, `Rand`, `Suspend`, `Spawn`, `Foreign[X]`) | All | **`E0301`** | `R-EFF-1`, `R-EFF-2` | `checker.rs` AST walk over lowered `Try`/`Match`/`While`. |
| `print`/`log` of `Classified` inside `Result`/`Option`/`Validated` | `Result`, `Option`, `Validated` | **`E0406`** | `R-SND-6` | `holds_wrapper_in` / `not_loggable`. |
| Non-idempotent call, `Clock`/`Rand`, or `Convert` in `idempotent fn` | All | **`E0408`** | `R-SND-8` | `calls_in_expr` on `Try`/`With`/`par` `Convert`. |

---

## 4. Zero-Cost HIR/MIR Equivalence Proof (10-Step Pipeline)

### 4.1 10-Step `Result[E, T]` Pipeline: `for` vs. Hand-Written `?` vs. Nested `match`

Consider a 10-step pipeline (`x1 <- e1(); ...; x10 <- e10(x9)` yielding `final_expr`):

**Exact MIR trace per step `i` (`1..=10`) under `TryBlock` + `ExprKind::Try` (`mir_lower.rs:2162-2182, 1114-1143`):**
1. **`sw_bb` (from `e_i` `Terminator::Call` target):**
   - At **MIR-O0**: `Assign(s_i, Rvalue::Use(Move(d_i)))` (`mir_lower.rs:2166`), then `Terminator::Switch { scrut: s_i, arms: [("Ok", ok_bb), (None, err_bb)] }`.
   - At **MIR-O1 (`mir_opt::retarget_defs`, `mir_opt.rs:359-440`)**: `d_i` has 1 def (`Call.dest`) and 1 use (`s_i = move d_i` at statement 0 of `sw_bb`). `retarget_defs` retargets `Call.dest` directly to `s_i` and deletes `s_i = move d_i`. **`sw_bb` has `0` statements before `Switch`.**
2. **`err_bb`:**
   - `Assign(err_i, Rvalue::Payload { of: s_i, idx: 0 })`
   - *(optional `Call` to `convert` if `E_step != E_out`)*
   - `Assign(ret_i, Rvalue::Builtin { name: "Err", args: [Move(err_i)], checked: true })`
   - `n_live_drops` `StmtKind::Drop` (`i - 1` drops for live `x_1..x_{i-1}` in reverse order) + `WithClose { keep: None }` for any open `with` resources
   - At function level: `Terminator::Return(Move(ret_i))` (**0 `Goto`**); as an inner expression: `Assign(try_res, Move(ret_i))` + `Terminator::Goto(try_exit)`.
3. **`ok_bb`:**
   - `Assign(x_i, Rvalue::Payload { of: s_i, idx: 0 })` (retargeted directly into `x_i` by `bind_value` at `mir_lower.rs:453-467`). Step `i + 1` begins immediately in `ok_bb`.

**Exact 10-Step CFG Comparison (all counts verified against `mir.rs`, `mir_lower.rs`, `mir_opt.rs`):**

| Metric (10-Step `Result` Chain) | Hand-Written `?` (fn-level) | `for { ... } yield` (fn-level `?`) | `for { ... } yield` (inner expr `try_exit`) | Hand-Written Nested `match` (`mir_lower.rs:2275-2360`) |
|---|---:|---:|---:|---:|
| **Basic blocks** (`entry` + steps + tail) | **31** | **31** (`3`/step) | **32** (`+1` `try_exit`) | **51** (`5`/step: `sw`, `ok`, `err`, `fail`, `end`) |
| **`Terminator::Call`** | **10** | **10** | **10** | **10** |
| **`Terminator::Switch`** | **10** | **10** | **10** | **10** |
| **`Terminator::Return`** | **11** | **11** | **1** | **1** |
| **`Terminator::Goto`** | **0** | **0** | **10** | **20** |
| **`Terminator::Unreachable`** | **0** | **0** | **0** | **10** (kept by `remove_dead_blocks` via `Switch.arms`) |
| **`Assign` (MIR-O0 -> MIR-O1)** | `41 -> 31` | `41 -> 31` | `51 -> 41` | `~51 -> 31` (+10 `Err` bubbling moves) |
| **Hot `Ok` path dynamic instructions** | `10` Call + `10` Switch + `10` Payload + `1` Ok + `1` Return | **Identical** | **Identical** (+1 `Goto(try_exit)`) | `10` Call + `10` Switch + `10` Payload + `10` Use + `10` `Goto` |
| **Static `Drop`s across `err_bb`s** | `45` ($O(N^2)$: $\sum_{k=1}^{10}(k-1)$) | `45` | `45` | `0` in `err_bb` (`end_bb` unwinds instead) |
| **Dynamic `Drop` cost on `Ok` path** | **0** | **0** | **0** | `10` scope drops on `Plain` = 0 C lines |
| **Heap allocations / closures / vtables** | **0 / 0 / 0** *(unless `self.sm`)* | **0 / 0 / 0** *(unless `self.sm`)* | **0 / 0 / 0** *(unless `self.sm`)* | **0 / 0 / 0** *(unless `self.sm`)* |

**Honest C Backend Accounting (`cgen_mir.rs`):**
- **Static $O(N^2)$ `Drop`s:** At step `k`, `err_bb` emits `k - 1` static `Drop`s (`45` total for `N=10`). On the `Ok` path, **0** execute. For `Class::Plain` / `Prov::Borrowed` locals, `drop_local` (`cgen_mir.rs:5874-5930`) emits **0 C lines**. For `Class::Unique` locals in non-`Suspend` functions (`!self.sm`), `cgen_mir.rs:3372-3385` places droppable locals in a stack-allocated `<cn>_pframe` struct (`0` heap allocations).
- **Stack vs. coroutine frame (`!self.sm` vs `self.sm`):** Locals stay on the C stack (`!self.sm`) **only when the enclosing function has no `Suspend`**. When a function performs `Suspend` (`self.sm == true`), locals live in the heap coroutine frame (`rt_fhdr`) — identical to hand-written `?` or `match` (**0 extra allocations** introduced by `for`).

### 4.2 `Option[T]` and `Iter[T]` Equivalence

- **`Option[T]`:**
  - Lowering via `match_expr` produces the 5-block/step CFG (`51` blocks, `20` `Goto`, `10` `Unreachable` for 10 steps).
  - Extending `try_expr` internally for `Option` in `FOR-2` (`Switch` on `("Some", some_bb)` / `(None, none_bb)`) achieves the **exact 3-block/step CFG** (`31` blocks, `0` `Goto`, `0` `Unreachable`), compiling in `cgen_mir.rs:5722-5779` to `if (sv == NULL)` for niche-pointer `Option`s and `switch (sv.tag)` otherwise.
- **`Iter[T]` (`0..n`, `Vec[T]`, `Bytes`):**
  - Lowers to a **3-block `while` skeleton** (`head`, `body_bb`, `exit`) identical to hand-written `for i in 0..n` (`mir_lower.rs:1384-1410`).
  - Emits `RangeFact::LoopBound` (`mir_hir.rs:43`), so `mir_opt::eliminate_checks_with` (`mir_opt.rs:1076-1150`) deletes `Check::Overflow` on `i + 1` and `Check::Bounds` on `bytes_get` (`0` bounds checks at MIR-O1).
  - **0 closures, 0 virtual calls, 0 heap allocations** unless explicitly materialized into `Vec[Out]` (1 allocation on first push).

---

## 5. Comparative Corpus of 10 Real Enterprise Cases

All 10 cases use real `std/` APIs from this repository, conform strictly to the EBNF and Stage-A `Validated` rules in Sections 2–3 (`let` for pure bindings, `Disk` not `Fs`, `pod_elem` error types for `Validated`, `with <-` only in `Result`, no unspec'd combinators), and mark all **After** MIR counts as `(structural estimate, unverified)` until `FOR-1..FOR-6` execute.

- **LOC:** Non-blank, non-comment lines of the target pipeline function(s).
- **Surface $M$:** $1 + D$ counting surface decision points (`if`, `while`, `match` arm beyond first, `?`, `&&`/`||`, `<-`, `with <-`, `par` arm).

### Case 1: Multi-Step SQLite Double-Entry Ledger Transfer (`std/sqlite`, `std/money`)
**Effects:** `with Foreign[Sqlite]` | **Carriers:** `Result[SqlError, ...]`, `Result[MoneyError, Money]` -> `Result[TransferErr, Int]`

*Before (`match` + `?` + `with db` + manual `finalize`/`ROLLBACK`):*
```caiman
fn exec_debit_credit(db: borrow Db, from_id: Int, to_id: Int, amt: Money): Result[TransferErr, Int] with Foreign[Sqlite] {
    let q_st = sqlite_prepare(db, "SELECT balance_minor, ccy FROM accounts WHERE id = ?1")?;
    discard sqlite_bind_int(db, q_st, 1, from_id);
    var bal_minor = 0;
    var bal_ccy = 0;
    match sqlite_step(db, q_st) {
        Ok(has_row) => {
            if !has_row { discard sqlite_finalize(db, q_st); return Err(TransferErr::NotFound); }
            bal_minor = sqlite_col_int(db, q_st, 0);
            bal_ccy = sqlite_col_int(db, q_st, 1);
        },
        Err(e) => { discard sqlite_finalize(db, q_st); return Err(convert(e)); },
    }
    discard sqlite_finalize(db, q_st);
    let cur = money_new(bal_minor, bal_ccy)?;
    let next_bal = money_sub(cur, amt)?;
    if next_bal.minor < 0 { return Err(TransferErr::InsufficientFunds); }
    let u1 = sqlite_prepare(db, "UPDATE accounts SET balance_minor = ?1 WHERE id = ?2")?;
    match sqlite_bind_int(db, u1, 1, next_bal.minor) {
        Ok(_) => match sqlite_bind_int(db, u1, 2, from_id) {
            Ok(_) => match sqlite_step(db, u1) {
                Ok(_) => { discard sqlite_finalize(db, u1); },
                Err(e) => { discard sqlite_finalize(db, u1); return Err(convert(e)); },
            },
            Err(e) => { discard sqlite_finalize(db, u1); return Err(convert(e)); },
        },
        Err(e) => { discard sqlite_finalize(db, u1); return Err(convert(e)); },
    }
    let u2 = sqlite_prepare(db, "UPDATE accounts SET balance_minor = balance_minor + ?1 WHERE id = ?2 AND ccy = ?3")?;
    discard sqlite_bind_int(db, u2, 1, amt.minor);
    discard sqlite_bind_int(db, u2, 2, to_id);
    discard sqlite_bind_int(db, u2, 3, amt.ccy);
    match sqlite_step(db, u2) {
        Ok(_) => {
            let changed = sqlite_changes(db);
            discard sqlite_finalize(db, u2);
            if changed != 1 { return Err(TransferErr::NotFound); }
        },
        Err(e) => { discard sqlite_finalize(db, u2); return Err(convert(e)); },
    }
    let ins = sqlite_prepare(db, "INSERT INTO ledger (from_id, to_id, minor, ccy) VALUES (?1, ?2, ?3, ?4)")?;
    discard sqlite_bind_int(db, ins, 1, from_id);
    discard sqlite_bind_int(db, ins, 2, to_id);
    discard sqlite_bind_int(db, ins, 3, amt.minor);
    discard sqlite_bind_int(db, ins, 4, amt.ccy);
    match sqlite_step(db, ins) {
        Ok(_) => { discard sqlite_finalize(db, ins); },
        Err(e) => { discard sqlite_finalize(db, ins); return Err(convert(e)); },
    }
    Ok(sqlite_last_rowid(db))
}

pub fn transfer(db_path: Str, from_id: Int, to_id: Int, amt: Money): Result[TransferErr, Int] with Foreign[Sqlite] {
    with db = sqlite_open(db_path, false)? {
        discard sqlite_exec(db, "BEGIN IMMEDIATE")?;
        match exec_debit_credit(db, from_id, to_id, amt) {
            Ok(row_id) => match sqlite_exec(db, "COMMIT") {
                Ok(_) => Ok(row_id),
                Err(e) => { discard sqlite_exec(db, "ROLLBACK"); Err(convert(e)) },
            },
            Err(e) => { discard sqlite_exec(db, "ROLLBACK"); Err(e) },
        }
    }
}
```

*After (`for { ... } yield` + scoped `with` + `resource type SqlTx` or `in_tx` helper):*
```caiman
fn exec_debit_credit(db: borrow Db, from_id: Int, to_id: Int, amt: Money): Result[TransferErr, Int] with Foreign[Sqlite] {
    for {
        bal      <- query_acct_bal(db, from_id);
        cur      <- money_new(bal.minor, bal.ccy);
        next_bal <- money_sub(cur, amt);
        _        <- ensure(next_bal.minor >= 0, TransferErr::InsufficientFunds);
        _        <- exec_debit(db, from_id, next_bal.minor);
        changed  <- exec_credit(db, to_id, amt);
        _        <- ensure(changed == 1, TransferErr::NotFound);
        _        <- exec_ledger_insert(db, from_id, to_id, amt)
    } yield sqlite_last_rowid(db)
}

pub fn transfer(db_path: Str, from_id: Int, to_id: Int, amt: Money): Result[TransferErr, Int] with Foreign[Sqlite] {
    for {
        with db <- sqlite_open(db_path, false);
        _       <- sqlite_exec(db, "BEGIN IMMEDIATE");
        row_id  <- commit_or_rollback(db, exec_debit_credit(db, from_id, to_id, amt))
    } yield row_id
}
```
| Metric | Before | After |
|---|---|---|
| LOC / Depth / Surface $M$ | 62 / 5 / $M=17$ | 19 / 1 / $M=11$ |
| MIR Profile | 7 `Switch` + 6 duplicated `finalize` paths + `WithClose` | `(structural estimate, unverified)` Linear `Switch` chain (3 blocks/step) + `WithClose(db)` + 0 extra allocs |

### Case 2: DDD/CQRS Aggregate Command + Broker Outbox (`std/kafkanet`, `std/crypto`, `std/sqlite`)
**Effects:** `with Net, Suspend, Clock, Foreign[Crypto], Foreign[Sqlite]`

*Before:*
```caiman
fn handle_hold_best(
    gw_key: borrow Bytes, pass_body: borrow Bytes, pass_mac: borrow Bytes,
    idem_cache: borrow Bytes, idem_key: Int, k_seats: Int,
    k_conn: borrow Conn, k_state: var Bytes, topic: borrow Bytes, db: borrow Db
): Result[CmdErr, SeatHoldReceipt] with Net, Suspend, Clock, Foreign[Crypto], Foreign[Sqlite] {
    let expected = hmac_sha256(gw_key, pass_body)?;
    if !ct_equal(expected, pass_mac) { return Err(CmdErr::InvalidPass); }
    match cache_lookup(idem_cache, idem_key) {
        Some(prev_receipt) => { return Ok(prev_receipt); },
        None => {},
    }
    let ev = domain_decide_hold(k_seats, idem_key)?;
    var batch = kf_batch_new(wall_clock_ms());
    discard kf_batch_add(batch, bytes_from_str("hold"), true, ev.payload, 0);
    discard kf_batch_finish(batch);
    let offset = kn_produce(k_conn, k_state, topic, ev.section, batch, -1, 800);
    if offset < 0 { return Err(CmdErr::BrokerFail(offset)); }
    let st = sqlite_prepare(db, "INSERT INTO outbox (section, offset, hold_id) VALUES (?1, ?2, ?3)")?;
    discard sqlite_bind_int(db, st, 1, ev.section);
    discard sqlite_bind_int(db, st, 2, offset);
    discard sqlite_bind_int(db, st, 3, ev.hold_id);
    match sqlite_step(db, st) {
        Ok(_) => { discard sqlite_finalize(db, st); },
        Err(e) => { discard sqlite_finalize(db, st); return Err(convert(e)); },
    }
    Ok(ev.receipt)
}
```

*After:*
```caiman
fn handle_hold_best(
    gw_key: borrow Bytes, pass_body: borrow Bytes, pass_mac: borrow Bytes,
    idem_cache: borrow Bytes, idem_key: Int, k_seats: Int,
    k_conn: borrow Conn, k_state: var Bytes, topic: borrow Bytes, db: borrow Db
): Result[CmdErr, SeatHoldReceipt] with Net, Suspend, Clock, Foreign[Crypto], Foreign[Sqlite] {
    for {
        expected  <- hmac_sha256(gw_key, pass_body);
        _         <- ensure(ct_equal(expected, pass_mac), CmdErr::InvalidPass);
        _         <- check_idem_miss(cache_lookup(idem_cache, idem_key));
        ev        <- domain_decide_hold(k_seats, idem_key);
        let batch  = build_hold_batch(wall_clock_ms(), ev.payload);
        offset    <- check_produce(kn_produce(k_conn, k_state, topic, ev.section, batch, -1, 800));
        _         <- db_insert_outbox(db, ev.section, offset, ev.hold_id)
    } yield ev.receipt
}
```
| Metric | Before | After |
|---|---|---|
| LOC / Depth / Surface $M$ | 28 / 3 / $M=11$ | 10 / 1 / $M=7$ |
| MIR Profile | 6 `Switch`/`If` + `Suspend` frame (`self.sm`) | `(structural estimate, unverified)` 6 `Switch` (3 blocks/step) + identical `self.sm` frame, 0 extra allocs |

### Case 3: ETL Ingestion & Multi-Field `Validated` Pipeline (`std/csv`)
**Effects:** Pure | **Carriers:** `RowErr` is a payload-free POD enum (Stage-A `Vec[RowErr]` valid under `E0111`).

*Before:*
```caiman
fn validate_csv_row(row: borrow Bytes, names: borrow Bytes): Result[Vec[RowErr], TxRow] {
    var errs: Vec[RowErr] = vec_new();
    if vb_len(row) != 4 { vec_push(errs, RowErr::BadFieldCount); return Err(errs); }
    var acct = -1;
    match csv_int(vb_get(row, 0)) {
        Some(a) => { if a >= 1000 { acct = a; } else { vec_push(errs, RowErr::BadAccount); } },
        None => { vec_push(errs, RowErr::BadAccount); },
    }
    var ts_ms = 0;
    match csv_ts(vb_get(row, 1)) { Some(t) => { ts_ms = t; }, None => { vec_push(errs, RowErr::BadTimestamp); } }
    var cents = 0;
    match csv_float(vb_get(row, 2)) {
        Some(x) => { let c = to_int(round(x * 100.0)); if c > 0 { cents = c; } else { vec_push(errs, RowErr::BadAmount); } },
        None => { vec_push(errs, RowErr::BadAmount); },
    }
    let cidx = csv_header_index(names, vb_get(row, 3));
    if cidx < 0 { vec_push(errs, RowErr::BadCountry); }
    if vec_len(errs) > 0 { return Err(errs); }
    Ok(TxRow { account: acct, ts_ms: ts_ms, cents: cents, country_idx: cidx })
}
```

*After:*
```caiman
fn validate_csv_row(row: borrow Bytes, names: borrow Bytes): Validated[RowErr, TxRow] {
    for {
        _ <- ensure_valid(vb_len(row) == 4, RowErr::BadFieldCount);
        par {
            acct  <- parse_acct(vb_get(row, 0));
            ts_ms <- ok_or_row(csv_ts(vb_get(row, 1)), RowErr::BadTimestamp);
            cents <- parse_cents(vb_get(row, 2));
            cidx  <- parse_country(names, vb_get(row, 3))
        }
    } yield TxRow { account: acct, ts_ms: ts_ms, cents: cents, country_idx: cidx }
}
```
| Metric | Before | After |
|---|---|---|
| LOC / Depth / Surface $M$ | 22 / 3 / $M=12$ | 10 / 2 / $M=6$ |
| MIR Profile | Eager `vec_new` + 4 mutable sentinels | `(structural estimate, unverified)` 1 guard `Switch` + 4 `par` `Switch` + lazy `var _errs = vec_new()` (0 allocs on `Valid`) |

### Case 4: REST Endpoint Validation & `Classified[Str]` PAN Wrapping (`std/rest`, `std/jsondecode`, `std/classified`)
**Effects:** Pure | **Carriers:** `PayFieldErr` is a POD enum (`BadAmount`, `BadCcy`, `BadPan`) satisfying Stage-A `E0111`; `validate_fields` returns `Validated[PayFieldErr, PayFields]` and bridges to `Result[RestFail, PaymentCmd]` via `to_result` (avoiding unparseable `Convert[Vec[PayFieldErr], RestFail]`).

*Before:*
```caiman
fn decode_payment_cmd(
    path: borrow Bytes, caps: var Bytes, http_st: borrow Bytes, body: borrow Bytes, sc: borrow Bytes, w: var Bytes
): Bool {
    if !rest_match(path, "/merchants/:id/payments", caps) { rest_error_plain(w, 404, "not_found"); return false; }
    var merchant_id = -1;
    match rest_cap_int(path, caps, 0) {
        Some(id) => { merchant_id = id; },
        None => { rest_error_plain(w, 400, "bad_merchant_id"); return false; },
    }
    let ct = rest_body_status(http_st, true);
    if ct != 0 { rest_error_plain(w, ct, "unsupported_media_type"); return false; }
    let slots = rest_decode(body, sc, 0);
    if !jd_ok(slots) { rest_error_json(w, rest_status_of(slots), rest_code_of(jd_err(slots)), slots, sc); return false; }
    let minor = jd_get_int(slots, 0);
    let ccy = jd_get_int(slots, 1);
    let pan_raw = jd_get_str(slots, 2);
    var errs: Vec[PayFieldErr] = vec_new();
    if minor <= 0 { vec_push(errs, PayFieldErr::BadAmount); }
    if ccy != 840 && ccy != 978 { vec_push(errs, PayFieldErr::BadCcy); }
    if len(pan_raw) < 13 || len(pan_raw) > 19 { vec_push(errs, PayFieldErr::BadPan); }
    if vec_len(errs) > 0 { rest_error_plain(w, 422, "validation_failed"); return false; }
    let pan: Classified[Str] = classify(pan_raw);
    let cmd = PaymentCmd { merchant: merchant_id, minor: minor, ccy: ccy, pan: pan };
    var out = bytes_with_cap(128);
    js_w_open_obj(out);
    js_w_member_int(out, bytes_from_str("merchant"), cmd.merchant);
    js_w_member_str(out, bytes_from_str("pan"), bytes_from_str(cls_mask_last(cmd.pan, 4)));
    js_w_close_obj(out);
    discard rest_json(w, 201, out, 0);
    true
}
```

*After:*
```caiman
fn validate_pay_fields(slots: borrow Bytes): Validated[PayFieldErr, PayFields] {
    for {
        par {
            amt <- validate_positive(jd_get_int(slots, 0));
            ccy <- validate_ccy(jd_get_int(slots, 1));
            pan <- validate_pan(jd_get_str(slots, 2))
        }
    } yield PayFields { minor: amt, ccy: ccy, pan: pan }
}

fn decode_payment_cmd(
    path: borrow Bytes, caps: var Bytes, http_st: borrow Bytes, body: borrow Bytes, sc: borrow Bytes
): Result[RestFail, PaymentCmd] {
    for {
        _           <- ensure(rest_match(path, "/merchants/:id/payments", caps), RestFail::Status(404));
        merchant_id <- ok_or_rest(rest_cap_int(path, caps, 0), 400);
        let ct       = rest_body_status(http_st, true);
        _           <- ensure(ct == 0, RestFail::Status(ct));
        slots       <- decode_or_rest(body, sc);
        fields      <- map_validation_fail(to_result(validate_pay_fields(slots)), 422)
    } yield PaymentCmd { merchant: merchant_id, minor: fields.minor, ccy: fields.ccy, pan: fields.pan }
}
```
| Metric | Before | After |
|---|---|---|
| LOC / Depth / Surface $M$ | 29 / 2 / $M=14$ | 17 / 2 / $M=9$ |
| MIR Profile | 9 `If`/`Switch` + `vec_new` | `(structural estimate, unverified)` 5 sequential `Switch` + 3 `par` `Switch` + 0 allocs on valid requests |

### Case 5: TLS + Network Handshake + Audited `Classified[Str]` Reveal (`std/tls`, `std/classified`, `std/io`)
**Effects:** `with Net, Suspend, Clock, Foreign[Tls]`

*Before:*
```caiman
fn call_acquirer_tls(
    host: Str, port: Int, tls_ctx: Int, api_key: borrow Classified[Str],
    audit: Channel[RevealEntry], principal: Int, order_id: Int, out: var Bytes
): Result[AcqErr, Int] with Net, Suspend, Clock, Foreign[Tls] {
    net_deadline(5000);
    let conn_r = tcp_connect_to(host, port);
    net_deadline(0);
    with conn = conn_r? {
        match tls_session_new(tls_ctx, host) {
            None => Err(AcqErr::TlsInit),
            Some(sess) => match tls_connect(conn, sess, 5000) {
                Err(te) => { discard sess.close(); Err(convert(te)) },
                Ok(_) => match cls_reveal_str(api_key, audit, principal, 2, order_id, 1) {
                    Err(_) => { discard sess.close(); Err(AcqErr::AuditRefused) },
                    Ok(secret) => {
                        let req = bytes_from_str("AUTH " + secret + "\n");
                        match tls_send(conn, sess, req, 0, bytes_len(req), 5000) {
                            Err(te) => { discard sess.close(); Err(convert(te)) },
                            Ok(_) => {
                                let r = tls_recv(conn, sess, out, 5000);
                                discard tls_shutdown_send(conn, sess, 1000);
                                discard sess.close();
                                match r { Ok(n) => Ok(n), Err(te) => Err(convert(te)) }
                            },
                        }
                    },
                },
            },
        }
    }
}
```

*After:*
```caiman
fn call_acquirer_tls(
    host: Str, port: Int, tls_ctx: Int, api_key: borrow Classified[Str],
    audit: Channel[RevealEntry], principal: Int, order_id: Int, out: var Bytes
): Result[AcqErr, Int] with Net, Suspend, Clock, Foreign[Tls] {
    for {
        with conn <- connect_with_deadline(host, port, 5000);
        with sess <- ok_or_acq(tls_session_new(tls_ctx, host), AcqErr::TlsInit);
        _         <- tls_connect(conn, sess, 5000);
        secret    <- cls_reveal_str(api_key, audit, principal, 2, order_id, 1);
        let req    = bytes_from_str("AUTH " + secret + "\n");
        _         <- tls_send(conn, sess, req, 0, bytes_len(req), 5000);
        n         <- tls_recv(conn, sess, out, 5000);
        _         <- tls_shutdown_send(conn, sess, 1000)
    } yield n
}
```
| Metric | Before | After |
|---|---|---|
| LOC / Depth / Surface $M$ | 29 / 6 / $M=11$ | 13 / 1 / $M=8$ |
| MIR Profile | 4 duplicated `Close(sess)` paths | `(structural estimate, unverified)` 2 LIFO `WithClose` (`sess`, `conn`) + 6 `Switch` (`3` blocks/step), `self.sm` frame |

### Case 6: Stream Recovery, Snapshot Verification & Audit HMAC (`std/streamstore`, `std/audit`, `std/crypto`)
**Effects:** `with Disk, Foreign[Crypto]` *(Note: `checker.rs:20` recognizes `Disk`, not `Fs`.)*

*Before:*
```caiman
fn recover_and_tag(
    d: borrow SsDir, input_path: Str, cfg_digest: Int, hmac_key: borrow Bytes, st: var Bytes, scratch: var Bytes
): Result[RecErr, Bytes] with Disk, Foreign[Crypto] {
    with lk = ss_lock(d)? {
        with sink_f = ss_sink_open(d)? {
            let slot_bytes = match io_file_read_path(d.slot0, 1048576) {
                Ok(b) => b,
                Err(_) => return Err(RecErr::Store(SsErr::Io)),
            };
            match ss_snap_decode(slot_bytes, cfg_digest) {
                None => Err(RecErr::NoSnapshot),
                Some(snap) => {
                    if !ss_snap_load(slot_bytes, snap, st) { return Err(RecErr::Store(SsErr::BadState)); }
                    let chk = ss_input_check_file(input_path, snap.resume, scratch)?;
                    if chk != snap.input_chk { return Err(RecErr::Store(SsErr::InputChanged)); }
                    let tag_in = au_checkpoint_tag_input(snap.nrec, au_hash32(chk));
                    Ok(hmac_sha256(hmac_key, tag_in)?)
                },
            }
        }
    }
}
```

*After:*
```caiman
fn recover_and_tag(
    d: borrow SsDir, input_path: Str, cfg_digest: Int, hmac_key: borrow Bytes, st: var Bytes, scratch: var Bytes
): Result[RecErr, Bytes] with Disk, Foreign[Crypto] {
    for {
        with lk     <- ss_lock(d);
        with sink_f <- ss_sink_open(d);
        slot_bytes  <- io_file_read_path(d.slot0, 1048576);
        snap        <- ok_or_rec(ss_snap_decode(slot_bytes, cfg_digest), RecErr::NoSnapshot);
        _           <- ensure(ss_snap_load(slot_bytes, snap, st), RecErr::Store(SsErr::BadState));
        chk         <- ss_input_check_file(input_path, snap.resume, scratch);
        _           <- ensure(chk == snap.input_chk, RecErr::Store(SsErr::InputChanged));
        let tag_in   = au_checkpoint_tag_input(snap.nrec, au_hash32(chk));
        mac         <- hmac_sha256(hmac_key, tag_in)
    } yield mac
}
```
| Metric | Before | After |
|---|---|---|
| LOC / Depth / Surface $M$ | 21 / 4 / $M=10$ | 14 / 1 / $M=8$ |
| MIR Profile | 2 `WithClose` + 6 `Switch`/`If` | `(structural estimate, unverified)` 2 `WithClose` + 7 `Switch` (3 blocks/step), `!self.sm` stack/`pframe` |

### Case 7: ACL Policy Flatten, Dual-Control Approval & Audit Reveal (`std/acl`, `std/classified`)
**Effects:** `with Suspend` | **Carriers:** `Perm` implements `trait Permission` (`std/acl.cm:46`); `AuthErr` is a POD enum (or mapped via `to_result`) for `par`.

*Before:*
```caiman
enum Perm { ProposeRule, ApproveRule }
impl Permission for Perm {
    fn bit(self): Int { match self { Perm::ProposeRule => 0, Perm::ApproveRule => 1 } }
}

fn approve_and_reveal(
    policy: borrow Bytes, hier: borrow Bytes, tab: borrow SubjectTab,
    author_subj: borrow Bytes, approver_subj: borrow Bytes, rule_id: Int,
    threshold: borrow Classified[Int], audit: Channel[RevealEntry], sod_log: var Bytes
): Result[AuthErr, Int] with Suspend {
    let author = match acl_tab_find(tab, author_subj) {
        Some(p) => p, None => return Err(AuthErr::Acl(Denied::BadPrincipal)),
    };
    let approver = match acl_tab_find(tab, approver_subj) {
        Some(p) => p, None => return Err(AuthErr::Acl(Denied::BadPrincipal)),
    };
    let eff = acl_policy_flatten(policy, hier)?;
    let _g = acl_authorize_tab(eff, tab, author, Perm::ProposeRule)?;
    let app = acl_approve(eff, rule_id, author, approver, Perm::ApproveRule)?;
    acl_rec_push(sod_log, rule_id, 2, app.approver, app.subject, app.perm);
    if acl_sod_check(sod_log) != -1 { return Err(AuthErr::Acl(Denied::SameDuty)); }
    Ok(cls_reveal_int(threshold, audit, acl_principal_id(approver), 3, rule_id, 2)?)
}
```

*After:*
```caiman
fn approve_and_reveal(
    policy: borrow Bytes, hier: borrow Bytes, tab: borrow SubjectTab,
    author_subj: borrow Bytes, approver_subj: borrow Bytes, rule_id: Int,
    threshold: borrow Classified[Int], audit: Channel[RevealEntry], sod_log: var Bytes
): Result[AuthErr, Int] with Suspend {
    for {
        pair <- to_result(for {
            par {
                author   <- ok_or_bad_principal(acl_tab_find(tab, author_subj));
                approver <- ok_or_bad_principal(acl_tab_find(tab, approver_subj))
            }
        } yield PrincipalPair { author: author, approver: approver });
        eff  <- acl_policy_flatten(policy, hier);
        _g   <- acl_authorize_tab(eff, tab, pair.author, Perm::ProposeRule);
        app  <- acl_approve(eff, rule_id, pair.author, pair.approver, Perm::ApproveRule);
        let _ = acl_rec_push(sod_log, rule_id, 2, app.approver, app.subject, app.perm);
        _    <- ensure(acl_sod_check(sod_log) == -1, AuthErr::Acl(Denied::SameDuty));
        val  <- cls_reveal_int(threshold, audit, acl_principal_id(pair.approver), 3, rule_id, 2)
    } yield val
}
```
| Metric | Before | After |
|---|---|---|
| LOC / Depth / Surface $M$ | 17 / 2 / $M=10$ | 15 / 2 / $M=8$ |
| MIR Profile | 7 `Switch` + 1 `Suspend` | `(structural estimate, unverified)` 7 `Switch` + 1 `Suspend`, identical `self.sm` frame |

### Case 8: Payment Webhook Verification, Replay Guard & Observability (`std/crypto`, `std/jsondecode`, `std/obs`)
**Effects:** `with Suspend, Clock, Foreign[Crypto]`

*Before:*
```caiman
fn process_webhook(
    secret: borrow Bytes, ts_str: Str, sig_bytes: borrow Bytes, body: borrow Bytes,
    sc: borrow Bytes, actor_mb: Channel[PayResultMsg], log_buf: var Bytes
): Result[WhErr, Int] with Suspend, Clock, Foreign[Crypto] {
    let ts = parse_int(ts_str)?;
    let now_ms = wall_clock_ms();
    if now_ms - ts * 1000 > 300000 || ts * 1000 - now_ms > 60000 { return Err(WhErr::StaleReplay); }
    var signed = io_w_new(bytes_len(body) + 32);
    io_w_text(signed, ts_str); io_w_text(signed, "."); io_w_bytes(signed, body);
    let mac = hmac_sha256(secret, signed)?;
    if !ct_equal(mac, sig_bytes) { return Err(WhErr::BadSig); }
    let slots = jd_decode(sc, body, 0);
    if !jd_ok(slots) { return Err(WhErr::BadJson(jd_err(slots))); }
    let hold_id = jd_get_int(slots, 0);
    let status = jd_get_int(slots, 1);
    match send(actor_mb, PayResultMsg { hold_id: hold_id, status: status }) {
        Ok(_) => {}, Err(_) => return Err(WhErr::MailboxFull),
    }
    obs_log_begin(log_buf, 20, now_ms, "webhook"); discard obs_f_int(log_buf, "hold_id", hold_id); discard obs_log_end(log_buf);
    Ok(hold_id)
}
```

*After:*
```caiman
fn process_webhook(
    secret: borrow Bytes, ts_str: Str, sig_bytes: borrow Bytes, body: borrow Bytes,
    sc: borrow Bytes, actor_mb: Channel[PayResultMsg], log_buf: var Bytes
): Result[WhErr, Int] with Suspend, Clock, Foreign[Crypto] {
    for {
        ts      <- parse_int(ts_str);
        let now  = wall_clock_ms();
        _       <- ensure(now - ts * 1000 <= 300000 && ts * 1000 - now <= 60000, WhErr::StaleReplay);
        mac     <- hmac_sha256(secret, build_sig_input(ts_str, body));
        _       <- ensure(ct_equal(mac, sig_bytes), WhErr::BadSig);
        slots   <- decode_json_checked(body, sc);
        let hid  = jd_get_int(slots, 0);
        let st   = jd_get_int(slots, 1);
        _       <- send_or_full(actor_mb, PayResultMsg { hold_id: hid, status: st });
        let _    = log_webhook_ok(log_buf, now, hid, st)
    } yield hid
}
```
| Metric | Before | After |
|---|---|---|
| LOC / Depth / Surface $M$ | 18 / 2 / $M=10$ | 14 / 1 / $M=8$ |
| MIR Profile | 6 `Switch`/`If` + `Call(hmac)` + `Call(send)` | `(structural estimate, unverified)` 6 `Switch` (`3` blocks/step) + `self.sm` frame |

### Case 9: Quorum Lease Renewal & Fenced Broker Produce (`std/kafkanet`, `std/obs`)
**Effects:** `with Net, Suspend, Spawn, Clock`

*Before:*
```caiman
fn fenced_produce(
    v1: Channel[VoteReq], v2: Channel[VoteReq], v3: Channel[VoteReq],
    k_conn: borrow Conn, k_state: var Bytes, topic: borrow Bytes,
    batch: borrow Bytes, obs_ch: Channel[Int], epoch: Int
): Result[MeshErr, Int] with Net, Suspend, Spawn, Clock {
    let t0 = monotonic_ms();
    let rep = channel(3, Block);
    discard send(v1, VoteReq { epoch: epoch, reply: rep.clone() });
    discard send(v2, VoteReq { epoch: epoch, reply: rep.clone() });
    discard send(v3, VoteReq { epoch: epoch, reply: rep.clone() });
    var acks = 0; var i = 0;
    while i < 3 && acks < 2 {
        let vr = recv(rep);
        if vr.ok && vr.epoch == epoch { acks = acks + 1; }
        i = i + 1;
    }
    if acks < 2 { return Err(MeshErr::NoQuorum); }
    let elapsed = monotonic_ms() - t0;
    if elapsed >= 500 { return Err(MeshErr::FenceExpired); }
    let off = kn_produce(k_conn, k_state, topic, 0, batch, -1, 500 - elapsed);
    if off < 0 { return Err(MeshErr::Produce(off)); }
    var lost = 0;
    discard obs_send(obs_ch, obs_msg(2, 3, monotonic_ms() - t0), lost);
    Ok(off)
}
```

*After:*
```caiman
fn fenced_produce(
    v1: Channel[VoteReq], v2: Channel[VoteReq], v3: Channel[VoteReq],
    k_conn: borrow Conn, k_state: var Bytes, topic: borrow Bytes,
    batch: borrow Bytes, obs_ch: Channel[Int], epoch: Int
): Result[MeshErr, Int] with Net, Suspend, Spawn, Clock {
    for {
        let t0    = monotonic_ms();
        acks     <- gather_quorum(v1, v2, v3, epoch, 2);
        let spent = monotonic_ms() - t0;
        _        <- ensure(acks >= 2, MeshErr::NoQuorum);
        _        <- ensure(spent < 500, MeshErr::FenceExpired);
        off      <- check_produce(kn_produce(k_conn, k_state, topic, 0, batch, -1, 500 - spent));
        let _     = record_latency(obs_ch, monotonic_ms() - t0)
    } yield off
}
```
| Metric | Before | After |
|---|---|---|
| LOC / Depth / Surface $M$ | 24 / 3 / $M=10$ | 12 / 1 / $M=6$ |
| MIR Profile | Loop + 4 `Switch`/`If` | `(structural estimate, unverified)` `Call(gather_quorum)` + 3 `Switch` (`3` blocks/step) + `self.sm` |

### Case 10: Streaming Fraud Evaluation Batch Pipeline (`std/stream`, `std/rules`, `std/classified`)
**Effects:** `with Suspend` | **Carriers:** `Before` returns `unique type BatchResult { sent: Int, dropped: Vec[Int] }` (since `Result[Vec[Int], Int]` is `E0501` per §3.5); `After` uses `Iter` (`0..vec_len(batch)`) -> `Vec[Int]` (`pod_elem` compliant) summarized into `Validated[Int, Int]` (`Valid(sent_alerts)` | `Invalid(dropped_seqs)`).

*Before:*
```caiman
unique type BatchResult { sent: Int, dropped: Vec[Int] }

fn process_fraud_batch(
    cfg: borrow SeCfg, st: var Bytes, rules: borrow Bytes,
    batch: borrow Vec[TxAlertReq], out_ch: Channel[AlertMsg], seq0: Int
): BatchResult with Suspend {
    var dropped_seqs: Vec[Int] = vec_new();
    var sent_alerts = 0;
    var i = 0;
    while i < vec_len(batch) {
        let req = batch[i];
        let o = se_apply(cfg, st, req.ev, seq0 + i);
        if o.cls == 1 {
            let f = o.feat;
            let eval = rl_eval(rules, f, f.since_a);
            if eval.alert {
                se_mark_alert(st, req.ev.key, 0, req.ev.ts);
                let msg = AlertMsg { seq: seq0 + i, key: req.ev.key, score: eval.score, masked_alias: cls_mask_last(req.alias, 4) };
                match send(out_ch, msg) {
                    Ok(_) => { sent_alerts = sent_alerts + 1; },
                    Err(_) => { vec_push(dropped_seqs, seq0 + i); },
                }
            }
        }
        i = i + 1;
    }
    BatchResult { sent: sent_alerts, dropped: dropped_seqs }
}
```

*After (`Iter` comprehension collecting per-alert outcomes into `Vec[Int]`, then folding to `Validated[Int, Int]`):*
```caiman
// Returns Ok(0) when skipped (no alert), Ok(1) when sent, Err(seq) when channel send fails.
fn try_dispatch_alert(
    cfg: borrow SeCfg, st: var Bytes, rules: borrow Bytes,
    req: borrow TxAlertReq, out_ch: Channel[AlertMsg], seq: Int
): Result[Int, Int] with Suspend {
    let o = se_apply(cfg, st, req.ev, seq);
    if o.cls != 1 { return Ok(0); }
    let eval = rl_eval(rules, o.feat, o.feat.since_a);
    if !eval.alert { return Ok(0); }
    se_mark_alert(st, req.ev.key, 0, req.ev.ts);
    let msg = AlertMsg { seq: seq, key: req.ev.key, score: eval.score, masked_alias: cls_mask_last(req.alias, 4) };
    match send(out_ch, msg) { Ok(_) => Ok(1), Err(_) => Err(seq) }
}

fn process_fraud_batch(
    cfg: borrow SeCfg, st: var Bytes, rules: borrow Bytes,
    batch: borrow Vec[TxAlertReq], out_ch: Channel[AlertMsg], seq0: Int
): Validated[Int, Int] with Suspend {
    let outcomes: Vec[Int] = for {
        i       <- 0..vec_len(batch);
        let code = match try_dispatch_alert(cfg, st, rules, batch[i], out_ch, seq0 + i) {
            Ok(sent) => sent,
            Err(seq) => -(seq + 1),
        };
        if code != 0
    } yield code;
    finish_fraud_batch(outcomes) // counts code == 1 into Valid(sent_alerts), or -(code + 1) into Invalid(dropped_seqs)
}
```
*(Note: In `process_fraud_batch`, `outcomes` is built by `Iter` fusion into a 3-block `while` loop with `RangeFact::LoopBound` — 0 closures, 0 intermediate `Vec`s — and `finish_fraud_batch` counts exact `sent_alerts` vs `dropped_seqs`.)*

| Metric | Before | After |
|---|---|---|
| LOC / Depth / Surface $M$ | 25 / 4 / $M=7$ | 22 / 2 / $M=6$ |
| MIR Profile | Manual `while` + 3 `If`/`Switch` + `vec_push` | `(structural estimate, unverified)` 3-block `while` + `RangeFact::LoopBound` + `Switch(send)` |

### 5.1 Aggregate Summary Across the 10 Enterprise Cases

| # | Case | Effects | Before LOC / Depth / $M$ | After LOC / Depth / $M$ | After MIR Profile (All After MIR counts are structural estimates, unverified) |
|---|---|---|---|---|---|
| 1 | SQLite Ledger Transfer | `Foreign[Sqlite]` | 62 / 5 / 17 | 19 / 1 / 11 | 3-block/step `?` + `WithClose`, 0 extra allocs |
| 2 | DDD/CQRS Hold + Outbox | `Net, Suspend, Clock, Foreign[Crypto], Foreign[Sqlite]` | 28 / 3 / 11 | 10 / 1 / 7 | 6 `Switch`, `self.sm` frame, 0 extra allocs |
| 3 | ETL Multi-Field Validation | Pure | 22 / 3 / 12 | 10 / 2 / 6 | `par` `Switch` + `var _errs = vec_new()`, 0 allocs on `Valid` |
| 4 | REST API + Classified PAN | Pure | 29 / 2 / 14 | 17 / 2 / 9 | 5 `Switch` + 3 `par` `Switch`, 0 allocs on `Valid` |
| 5 | TLS + Audited Reveal | `Net, Suspend, Clock, Foreign[Tls]` | 29 / 6 / 11 | 13 / 1 / 8 | 2 LIFO `WithClose` + 6 `Switch`, `self.sm` frame |
| 6 | Stream Recovery + HMAC | `Disk, Foreign[Crypto]` | 21 / 4 / 10 | 14 / 1 / 8 | 2 LIFO `WithClose` + 7 `Switch`, `!self.sm` |
| 7 | ACL + SoD + Audit Reveal | `Suspend` | 17 / 2 / 10 | 15 / 2 / 8 | 7 `Switch` + `Suspend`, `self.sm` frame |
| 8 | Webhook Verify + Obs | `Suspend, Clock, Foreign[Crypto]` | 18 / 2 / 10 | 14 / 1 / 8 | 6 `Switch` + `Suspend`, `self.sm` frame |
| 9 | Quorum Lease + Produce | `Net, Suspend, Spawn, Clock` | 24 / 3 / 10 | 12 / 1 / 6 | `Call(gather_quorum)` + 3 `Switch`, `self.sm` |
| 10 | Fraud Batch Evaluation | `Suspend` | 25 / 4 / 7 | 22 / 2 / 6 | 3-block `while` + `RangeFact::LoopBound`, 0 closures |
| **Total** | **10 Enterprise Cases** | — | **275 / max 6 / 112** | **146 / max 2 / 77** | **-47% pipeline LOC, max nesting 6 -> 2, 0 closures** |

---

## 6. Owner Open Decisions (`O1..O7`) and Implementation Roadmap (`FOR-0..FOR-6`)

### 6.1 Owner Open Decisions Table (`O1..O7`)

| ID | Question | Options & Trade-offs | Recommendation | Reversal Trigger |
|---|---|---|---|---|
| **O1** | Closing delimiter: positional `yield` vs `=>` (`FatArrow`) vs `contextual_words` debt | **A:** Positional `yield <expr>` (mandatory after `}`): Scala-familiar, 0 collision with `yield()` builtin, `+0` `KEYWORDS`, but introduces an unlisted contextual word (`P6B_CLOSURES_EFFECTS_DESIGN.md:266` rejected `yield` under `13/10` debt).<br>**B:** `for { ... } => expr`: strictly `+0` keywords, `+0` contextual words (listed or unlisted), `+0` tokens; matches `match`/`examples`. | **Option B (`=>`)** on strict ratchet accounting; **Option A (`yield`)** if the owner grants an explicit `DECISIONS` exception for positional `yield` (mandatory after `}`) over `13/10` debt. | If blind-author tests show >20% parse errors with `=>` (favoring `yield`) or if `contextual_words` must strictly shrink to `<=10`. |
| **O1b** | Applicative block word: `par` vs `reserved_keywords` vs `all` / `validate` | **A:** Positional `par` inside `for { ... }` (`par { ... }`): `+0` `KEYWORDS`, unlisted positional word.<br>**B:** Reserve `par` (`31/35` `KEYWORDS`): clean diagnostics everywhere, spends 1 keyword slot.<br>**C:** `all { ... }` or `validate { ... }`: `all` collides with `E1303` reserved concurrency scope (`docs/spec/ERROR_CODES.md`). | **Option A** (positional `par` inside `for` only, or **Option B** if `par` is also desired outside `for`). | If `par` is promoted to a standalone expression outside `for { ... }`. |
| **O2** | Bind operator `<-`: `Tok::LeftArrow` vs adjacent `Lt`+`Minus` vs `in` | **A:** `Tok::LeftArrow` in `lexer.rs` (`42` `Tok`s): clean lexer token, **breaks `a<-1`** (`a < -1` without spaces).<br>**B:** Adjacent `Tok::Lt` + `Tok::Minus` (`lt.end == minus.start`) in `parser.rs` only after `for`/`par` pattern: `+0` `Tok`s, preserves `a<-1`.<br>**C:** Reuse `in` (`v in expr`): `+0` tokens, conflates iteration with monadic bind. | **Option B** (adjacent `<`+`-` in `parser.rs`, keeping `Tok` at `41` and `a<-1` intact). | If future syntax needs `<-` in general expressions outside `for`/`par`. |
| **O3** | Pure binding inside `for`: `let pat = expr` vs bare `pat = expr` | **A:** Require `let pat = expr`: LL(1) at `let`, zero collision with `Stmt::SetVar` (`total = total + 1;` mutates outer `var`).<br>**B:** Bare `pat = expr` (Scala): silently shadows outer `var` or prevents `SetVar`. | **Option A** (require `let pat = expr`). | Never (`SIMPLICITY_DOCTRINE.md` §1 forbids silent shadowing of `var`). |
| **O4** | `Validated[E, T]` Stage-A `E0111` bounds vs widening `Vec` for `Str` errors | **A:** Ship `Validated[E, T]` over Stage-A `Vec[E]` (`pod_elem`: scalar/POD enums & structs, top-level `Str`) first; widen when Stage-B `Vec` lands.<br>**B:** Widen `pod_in` in `types.rs:9146` now to permit `Str` fields inside `Vec` elements (`cgen_mir.rs` pinning). | **Option A** (keep Stage-A `pod_elem` unchanged in `FOR-5`, widen automatically with Stage-B `Vec`). | If enterprise validation callers require `Str` messages inside error enums before Stage-B `Vec` lands. |
| **O5** | `Option[T]` early-exit `?`: internal `ForComp` lowering vs user-facing `opt?` | **A:** Keep user-written `opt?` rejected (`E0502`), using `Option` `?` lowering in `mir_lower.rs` solely for `for` over `Option`.<br>**B:** Enable `opt?` in any `Option`-returning function. | **Option A** (preserves existing `E0502` contract and corpus tests while achieving 3-block/step `Option` `for` parity). | If owner explicitly approves `opt?` in `docs/spec/CORE_CALCULUS.md` `R-RES-2`. |
| **O6** | Superseding `B-2355` `FC-b` and internal `TryBlock` vs cut list | **A:** `FOR-4` explicitly supersedes `P6B` `FC-b` (`for x in xs => e`) so only one comprehension syntax exists; `TryBlock` remains an internal compiler AST node for `FOR-2` even when surface `try { }` is cut.<br>**B:** Ship both `FC-b` and `for { ... } yield`. | **Option A** (one comprehension form; internal `TryBlock` mechanism retained). | If owner retains surface `try { }` or prefers `FC-b` for one-line collection comprehensions. |
| **O7** | Scoped resources inside `for`: `with res <- open()` vs outer `with` | **A:** Allow `with pat <- expr;` inside `Result` `for` comprehensions (`E0502` elsewhere), flattening nested `with { with { ... } }` pyramids.<br>**B:** Require outer `with r = open()? { for { ... } yield ... }`. | **Option A** (`with pat <- expr;` inside `Result` `for`, backed by existing `R-OWN-12` `WithClose`). | If `with` inside `for` causes diagnostic confusion when mixed with `Option` (`E0502`). |

### 6.2 Implementation Roadmap (`FOR-0..FOR-6`, Relay `B-2455..B-2461`)

1. **`FOR-0` (`B-2455`, `owner-decision`, size `S`):** Resolve `O1..O7` with owner and record in `DECISIONS.md` (and `tools/layers/complexity_counts.tsv` if `GRAMMAR.ebnf` grows).
2. **`FOR-1` (`B-2456`, `language-core`, size `S`, depends `B-614`, `FOR-0`):** Add `ForComp`, `ForClause`, `ParArm` AST + parser (`LL(2)` `for {`), `GRAMMAR.ebnf`, `complexity_ratchet.py` verification.
3. **`FOR-2` (`B-2457`, `types-traits`, size `M`, depends `FOR-1`):** Type-check `Option[T]` and `Result[E, T]` comprehensions, enforce `for_carrier == Result` on `with <-` (`E0502`/`E0503`), `Convert` resolution, and internal `Option` early-exit lowering in `mir_lower.rs`.
4. **`FOR-3` (`B-2458`, `checker-soundness`, size `M`, depends `FOR-2`, `B-2310`):** Lower `ForComp` before `templower::normal_form` and second-pass recheck; lower `Result` via `TryBlock`+`Try`+`With`, `if`-guard `is` via `match` (`B-2310` bypass), `user: true` step bindings (`L580`/`E0119`), and `E0107`/`E0115`/`E0119`/`E0202`/`E0408` tests.
5. **`FOR-4` (`B-2459`, `codegen`, size `M`, depends `FOR-3`, related `B-2355`, `B-2359`):** Fused `Iter` (`0..n`, `Vec[T]`, `Bytes`) + `if` guard `while` lowering (superseding `FC-b`), `E0111` `Vec` materialization, `E1405`/`E1411` `break`/`continue` rejection, `E0118` lending, `E0114` outer-move rejection, `--emit-allocs` check.
6. **`FOR-5` (`B-2460`, `types-traits`, size `M`, depends `FOR-3`):** Add `Ty::Validated` across the ~15 recursive type walkers, `par { ... }` lowering (`var _errs: Vec[E_acc] = vec_new()`, Stage-A `E0111` bounds, `Resource`/`Suspend` guards, `Convert` `E0408` check).
7. **`FOR-6` (`B-2461`, `testing`, size `M`, depends `FOR-2`, `FOR-3`, `FOR-4`, `FOR-5`):** Verify 10-step MIR CFG parity (`3`-block/step `Result`/`Option`, `3`-block `Iter` `while`), `mir_verify`, dual-engine (`interp`, `mir`, `cgen_mir`) + ASan/LSan soundness suite.
