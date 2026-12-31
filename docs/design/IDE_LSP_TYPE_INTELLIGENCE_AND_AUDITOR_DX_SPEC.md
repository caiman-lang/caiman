# IDE Type Intelligence, `caiman lsp`, and Human Auditor Developer Experience

Status: draft
Area: tooling-devex
Covers: prototype/src/lexer.rs, prototype/src/parser.rs, prototype/src/diag.rs, prototype/src/types.rs, prototype/src/checker.rs, prototype/src/allocs.rs, prototype/src/audit.rs, prototype/src/fix_snippets.rs, docs/design/SELF_DOCUMENTED_DX_AND_MCP_SPEC.md, docs/design/SIMPLICITY_DOCTRINE.md

**Date:** 2026-12-30 (base `31a40ea2a`). **Supersedes:** none. **Builds on:** [SELF_DOCUMENTED_DX_AND_MCP_SPEC.md](SELF_DOCUMENTED_DX_AND_MCP_SPEC.md), [FRONT_END_DESIGN.md](FRONT_END_DESIGN.md), [SIMPLICITY_DOCTRINE.md](SIMPLICITY_DOCTRINE.md), [LANG_AUDIT.md](../spec/LANG_AUDIT.md), [ALLOC_REPORT_SPEC.md](../spec/ALLOC_REPORT_SPEC.md), and sibling v1 specifications [CONTEXT_CONCURRENCY_SYNC_AND_SELECT_SPEC.md](CONTEXT_CONCURRENCY_SYNC_AND_SELECT_SPEC.md) (`D1`), [CORE_TYPE_SYSTEM_DI_AND_LIFETIMES_SPEC.md](CORE_TYPE_SYSTEM_DI_AND_LIFETIMES_SPEC.md) (`D2`), [ENTERPRISE_ERRORS_AND_MIDDLEWARE_PIPELINE_SPEC.md](ENTERPRISE_ERRORS_AND_MIDDLEWARE_PIPELINE_SPEC.md) (`D3`), and [COLLECTION_OPS_CLOSURES_SDK_AND_GPU_SPEC.md](COLLECTION_OPS_CLOSURES_SDK_AND_GPU_SPEC.md) (`D5`).

> **Design notice (nothing built yet):** Column-level spans (`ide_ast.rs`), error-recovering cursor completion (`ide_complete.rs`), `caiman lsp` (`lsp.rs`, `lsp_audit.rs`), and `editors/vscode/` are proposed designs; nothing in them is built on `main` yet. Every capability executes strictly inside the Rust compiler / `caiman` binary at author/audit time with **zero emitted C11 runtime overhead (`0 B`, `0` instructions)** and **`+0` language keywords**. Latency targets are explicitly marked `(unverified)` or pre-registered as measurable gate ratchets per [DECISIONS.md](../../DECISIONS.md) 62.3, 73.1, and 87.2.

## Glossary for the owner

- **Language Server Protocol (LSP):** The standard JSON-RPC 2.0 protocol spoken by VS Code, Cursor, Zed, Neovim, and JetBrains editors so one compiler-backed server (`caiman lsp`) provides instant autocomplete, hover documentation, jump-to-definition, and inline hints everywhere.
- **Error-recovering parser (`parse_for_ide`):** While a developer is typing `order.` or `match status {`, the file is temporarily incomplete. Instead of aborting on a syntax error and losing all type information, the IDE parser inserts a typed "cursor hole" node (`IdeDotHole`, `IdeVariantHole`) so the type checker still knows `order` is an `Order` and `status` is an `OrderStatus`.
- **Exhaustive `enum` next-variant ranking:** Tracking which `enum` variants are already handled in the earlier arms of a `match` block and placing the **next unhandled variant** (with its payload fields ready to tab through) at position `#1` in the completion popup.
- **UFCS (Uniform Function Call Syntax) discovery bridge:** Surfacing package functions whose receiver/primary argument matches `typeof(x)` when the developer types `x.` (for example, typing `conn.` on a `PgConn` offers `pg_query_ctx` and expands `conn.pg_query_ctx` into `pg_query_ctx(ctx, conn, ...)` using the `Context` in scope), so authors discover operations by type without memorizing module prefixes.
- **Inlay hints & CodeLens (Auditor Lenses):** Non-intrusive inline badges rendered by the editor (never written into the `.cm` file) showing compiler-proven facts—such as `/* with Net, Suspend */`, `/* 0-alloc fused while */`, `/* PII: Classified[Str] */`, or a compliance summary banner above `@wire_root`—so a human auditor sees effects, allocations, lifetimes, and PII boundaries at a glance.

---

## 1. Simplicity Doctrine & Zero-Noise Guarantee (`+0` Keywords, `+0` Runtime Cost)

A language feels effortless to write by hand and transparent to audit when **the type system drives the editor**, not when extra annotations clutter the source file:

| Metric (`tools/complexity_ratchet.py`) | Base (`31a40ea2a`) | `D6` Delta | Post-`D6` | Notes |
|---|---:|---:|---:|---|
| `reserved_keywords` | `30` (cap `35`) | **`+0`** | `30` (`31` with `D1` `select`) | Zero surface syntax added to `.cm`. |
| `contextual_words` | `13` (frozen debt) | **`+0`** | `13` | Zero contextual words. |
| `grammar_productions` (`GRAMMAR.ebnf`) | `127` | **`+0`** | `127` | Cursor holes exist only in `parse_for_ide` in-memory recovery. |
| `error_codes` / `warning_codes` | `99` / `15` | **`+0` / `+0`** | `99` / `15` | Enriches existing `E0505`, `E0506`, `E0706`, `E0107`, `E1401`, `E1402`, `E1417` `help:` lines. |
| **Compiled C11 runtime overhead** | `0 B` | **`+0 B`, `+0` instr** | **`0 B`** | `caiman-proto --emit-c` output on valid programs is **100% byte-identical**. |

---

## 2. Column-Accurate Spans & Error-Recovering Partial-AST Engine (`ide_ast.rs`)

### 2.1 Compact 16-Byte `Span` Without Batch Slowdown (`P-LSP-0`)

Today `prototype/src/diag.rs` records line numbers (`line`, `end_line`) without UTF-8 byte offsets or column indices (`col`), which prevents cursor-precise dot completion inside chained expressions like `prices.filter(p => p > 0).<CURSOR>`.

- **Compact `Copy` representation (`16 B`, `0` heap allocations):**
  ```rust
  #[derive(Clone, Copy, Debug, PartialEq, Eq)]
  pub struct Span {
      pub start_byte: u32,
      pub end_byte: u32,
      pub line: u32,
      pub col: u16,     // 1-based UTF-8 / UTF-16 mapped column
      pub end_col: u16, // same-line fast path; multi-line computed from line-start table
  }
  ```
- **Zero-regression batch ratchet (`P-LSP-0`):** Computing `start_byte`/`end_byte` and a per-file `Vec<u32>` line-offset table during lexing performs `0` per-token heap allocations and adds **`<= +1.0%` front-end instructions** on the 100k-LOC benchmark (`--time-front`).

### 2.2 Four Cursor-Hole Recovery Productions (`parse_for_ide`)

When `parse_for_ide(src, cursor_byte)` encounters an incomplete token at or immediately preceding `cursor_byte`, it synthesizes a typed AST placeholder and synchronizes at the next `;`, `,`, `)`, or `}` so all surrounding declarations and earlier statements in the block remain type-checked:

1. **`IdeDotHole { base: Box<Expr>, span: Span }` (`x.<CURSOR>`):**
   Recovers `order.`, `scope.db.`, or `items.filter(x => x > 0).` as a valid expression node whose receiver `base` is fully type-checked by `types.rs`.
2. **`IdePathHole { prefix: String, span: Span }` (`OrderStatus::<CURSOR>` or `pg.<CURSOR>`):**
   Recovers incomplete enum variant paths and qualified module types/functions (`B-865`).
3. **`IdeVariantHole { covered: Vec<String>, span: Span }` (`match` and `is` arms):**
   Inside `match s { OrderStatus::Pending => 1, <CURSOR> }` or `if res is Err(<CURSOR>)`, records the scrutinee expression `s` and the exact list of variant names already matched in sibling arms (`["Pending"]`), suppressing `E0505` non-exhaustiveness noise while the author is actively typing the next arm.
4. **`IdeFieldHole { ty_name: String, filled: Vec<String>, span: Span }` (`Order { id: 1, <CURSOR> }`):**
   Records the target `struct` type and the set of field names already populated so only missing fields are offered.

---

## 3. Seamless Type-Directed Completion & Code Synthesis (`ide_complete.rs`)

All completions come directly from `types.rs`, `checker.rs`, and `pkg.rs`—guaranteeing **zero hallucinated methods**, **strict package visibility (`E1501` / `E0706`)**, and **deterministic ranking**:

### 3.1 Smart `enum` Intelligence & "Next Missing Variant" Suggestion

1. **Sequential `match` arm intelligence (the "next variant" workflow):**
   Given:
   ```caiman
   enum PaymentState {
       Created,
       Authorized(AuthCode, Money128),
       Captured(ReceiptId),
       Refunded(ReasonCode),
   }
   ```
   When the author writes:
   ```caiman
   match state {
       PaymentState::Created => 0,
       // <-- cursor here (even before typing "PaymentState::"!)
   }
   ```
   `ide_complete` inspects `typeof(state) == PaymentState`, diffs `[Created, Authorized, Captured, Refunded]` against covered arm `[Created]`, and immediately suggests at rank `#1..#3`:
   - `#1` **`PaymentState::Authorized(auth_code, amount) => $0`** *(next unhandled variant in enum declaration order, pre-populated with snake_case binder names derived from payload types `AuthCode` and `Money128`!)*
   - `#2` `PaymentState::Captured(receipt_id) => $0`
   - `#3` `PaymentState::Refunded(reason_code) => $0`
   - `#4` **`[Fill all 3 remaining PaymentState arms]`** *(1-Tab batch expansion inserting `Authorized`, `Captured`, and `Refunded` arms at once!)*
   Already-covered `PaymentState::Created` is excluded (or demoted to bottom marked `already matched` to prevent `E1408` duplicate-arm errors).
2. **Expected-type `enum` completion everywhere (no prefix typing required):**
   In `set_state(order, <CURSOR>)`, `let st: PaymentState = <CURSOR>`, `return Ok(<CURSOR>)`, or `if st == <CURSOR>`, where expected type `T` is an `EnumDef`, the popup ranks `PaymentState::Created`, `PaymentState::Authorized($1, $2)`, etc. at the top automatically.
3. **Nested `Result` / `Option` / `Validated` pattern completion:**
   Inside `match res { Ok(v) => ..., <CURSOR> }` where `res: Result[PgError, Row]`, ranks both `Err(err) => $0` AND specific inner error arms `Err(PgError::Serialization) => $0`, `Err(PgError::TimedOut) => $0`, reminding the author to include `Err(_) => $0` when `PgError` is a foreign non-exhaustive error enum (`R-RES-6` / `E0506`).

### 3.2 Struct Fields, Linear Resources, Methods & `std/iter` Combinators (`x.<CURSOR>`)

When typing `.` after any expression `x` of resolved type `T` (unwrapping `borrow T`, `var T`, `unique T`, `dyn Trait`, `@wire` `ReqScope`, or container types), items are ranked in five clear tiers:

| Priority Tier | When Triggered | What Appears & Why It Feels Effortless |
|---|---|---|
| **Tier 1: Live Linear Resource Actions (`R-OWN-7`)** | `x` is an unclosed linear `resource type` (`PgTx`, `Lease[PgConn]`, `MutexGuard`, `DeadlineScope`, `InFlightTicket`) | Ranks `.commit()`, `.rollback()`, `.close()`, `scope_ctx(...)` **#1 with a `[must-close linear resource]` badge** so the author never hits `E0107`. |
| **Tier 2: Visible Fields / Missing Struct Fields** | `x` is a non-opaque `struct` (or inside ` package` that owns an `opaque` struct), `@wire` `ReqScope`/`AppScope`, or `Struct { a: 1, <CURSOR> }` | Shows all accessible fields with exact types (`order.total : Money128`, `scope.order_repo : borrow dyn OrderRepo`). **Opaque boundary (`E0706`):** outside `std/decimal`, `d.` on `Decimal128` hides internal `{ hi, lo, meta }` limbs and instead surfaces public operations `dec128_parts`, `dec128_add`, `dec128_write`! |
| **Tier 3: Inherent & Trait Methods + `std/iter` Combinators** | `T` implements traits, is `dyn Trait`, `Vec[A]`, `Map[K,V]`, `Bytes`, `Str`, `Option[A]`, `Result[E,A]`, `AppError`, or a fused iterator stage | Shows `.map(x => $0)`, `.filter(x => $0)`, `.fold($1, (acc, x) => $0)`, `.reduce((a, b) => $0)`, `.group_by(x => $0)`, `.collect_in(arena)`, `.to_vec()`, `.context(scope, "$1")` with **zero-cost fusion badges** (`0-alloc fused while`). |
| **Tier 4: Mode- & Effect-Smart Adaptation** | Method requires `var self` (e.g. `vec.push(...)`) on an immutable `let vec`, or requires `with Net, Suspend` inside a function lacking those effects | Still visible so the author isn't left guessing *"where did `.push` go?"*, tagged `(requires var)` or `(adds with Net, Suspend)` with an automatic **additionalTextEdit** that upgrades `let vec` -> `var vec` or appends `with Net, Suspend` to the enclosing `fn` signature on accept! |
| **Tier 5: UFCS Package Operation Discovery** | Imported package exposes `pub fn op(ctx: borrow Context, x: borrow T, ...)` or `pub fn op(x: borrow T, ...)` | Typing `conn.` on `PgConn` surfaces `pg_query_ctx(ctx, conn, sql, params)`! Accepting it rewrites `conn.pg_query_ctx` cleanly to `pg_query_ctx(ctx, conn, $1, $2)`, auto-filling `ctx` if a unique `Context` is in local scope (`D1`). |

### 3.3 CLI & AI Parity (`caiman complete` & Terminal Fix-Its)

The exact same `ide_complete.rs` engine powers:
1. **`caiman complete <file.cm>:<line>:<col> [--json]`** and MCP tool **`caiman_complete_at`** (extending [SELF_DOCUMENTED_DX_AND_MCP_SPEC.md](SELF_DOCUMENTED_DX_AND_MCP_SPEC.md)).
2. **Terminal diagnostic `help:` lines (`diag.rs`):**
   - `E0505` (non-exhaustive `match`): prints exact missing variants (`help: missing variants of PaymentState: Captured(ReceiptId), Refunded(ReasonCode)`).
   - `E0706` (opaque field access `d.hi` on `Decimal128`): names the public accessors (`help: Decimal128 is opaque to std/decimal; use dec128_parts(d), dec128_to_bin128(d), or dec128_write(buf, d)`).
   - `E1401` / `E1402` (unknown field, variant, or method `xs.filtr(...)`): ranks top-3 type-matched candidates by edit distance (`help: Vec[Int] has no operation 'filtr'; did you mean '.filter(x => ...)' or '.filter_map(x => ...)'?`).

---

## 4. Native Incremental Language Server: `caiman lsp` (`lsp.rs`)

- **Zero external runtime dependencies:** Compiled directly into the `caiman` Rust binary (`caiman lsp --stdio`); zero Node.js, Python, or JVM processes, zero network sockets, and strict workspace-root path sandboxing.
- **Two-tier incremental architecture (`P-LSP-1` `p95 <= 15 ms`):**
  1. **Package Interface Cache (`IdePackageCache`):** Caches exported function/type/trait/effect signatures and `CORE_MAP` metadata per dependency package keyed by SHA-256 of its `.cm` interface headers (`std/` + sibling packages load once in `< 40 ms` and are reused across edits).
  2. **Active-Buffer Function-Local Recheck:** Keystrokes inside a function body re-lex, `parse_for_ide`, and type-check **only the edited module** against cached sibling package interfaces (skipping MIR optimization and C emission until save/build), keeping `completion`, `hover`, and `signatureHelp` at **`p95 <= 15 ms` (`p99 <= 30 ms`)** on a 50-package 100k-LOC repository.
- **Hexagonal / `@wire` Navigation (`textDocument/implementation`):**
  Clicking *"Go to Implementations"* on a domain port trait method (`OrderRepo::save` on `borrow dyn OrderRepo`) jumps directly to every concrete adapter wired in `@wire` (`PgOrderRepo::save`) and `@wire_test` (`InMemOrderRepo::save`)!

---

## 5. Human Auditor Superpowers: Inline Safety, PII & Zero-Alloc Lenses (`lsp_audit.rs`)

For security, compliance (GDPR/PCI), and performance auditors reviewing `.cm` code, `caiman lsp` projects the exact truth of `checker.rs`, `allocs.rs`, `mono.rs`, and `audit.rs` directly into the editor via toggleable **Inlay Hints**, **Semantic Tokens**, and **CodeLenses**:

1. **Performance & Zero-Alloc Lenses (`allocs.rs` + `mono.rs`):**
   - Fused `std/iter` chains (`D5`) display `/* 0-alloc fused while */` at the consumer (`.sum()`, `.fold(...)`, `.collect_in(arena)`), whereas heap-allocating steps display `/* alloc: 1 Vec (Exact) */` or `/* alloc: Vec regrow */`—making accidental heap allocations inside hot loops immediately visible during code review!
2. **Effect, Lifetime & Mode Lenses (`checker.rs` + `wirelower.rs`):**
   - Inferred `let` types (`let amt /* : Money128 */ = ...`), inferred closure captures (`/* captures: borrow cfg, var acc */`), call-site effect propagation (`/* with Net, Suspend */`), `@pure` domain badges, and `@wire` lifetime tags (`/* @wire scoped | lazy bit #3 | 0-malloc */`).
3. **GDPR / PCI `Classified[T]` & PII Taint Lenses (`types.rs` + `audit.rs`):**
   - Every variable, parameter, struct field, or error carrying `Classified[T]` or `personal: true` (`D3`) renders a distinct **Semantic Token modifier (`caiman.classifiedPii`)** + inlay badge `/* PII: Classified[Str] */`.
   - Every audited unwrap (`cls_reveal` / `*_encode_audited`) renders `/* AUDITED PII REVEAL -> Channel[RevealEntry] */`.
4. **Live Compliance `--audit` CodeLens Banner (`audit.rs`):**
   Above `fn main`, `@wire_root`, `@export`, `@foreign`, and `ctx_detach`, a 1-line CodeLens summarizes the exact compiler audit footprint:
   `Audit: Effects=[Net, Clock, Suspend] | Foreign=0 | Peers=[127.0.0.1:5432] | PII Reveals=1 (audited) | Steady-State Allocs=0`
   Clicking the CodeLens opens the structured `caiman --audit` diff against `main` (`PV-3A`).

---

## 6. Pre-Registered Performance Ratchets & Guarantees (`G1..G8`)

| Ratchet ID | Measured Target | Pre-Registered Bar (*Set Before Start*) | Reversal Trigger |
|---|---|---|---|
| **`P-LSP-0`** | Batch `caiman-proto --time-front` on 100k-LOC `gen.py` corpus with 16B `line:col` `Span` | **`<= +1.0%` instructions:u**; `0` per-token heap allocs; **byte-identical `--emit-c`** | Store only `(start_byte: u32, end_byte: u32)` (`8 B`) on AST nodes and resolve `(line, col)` lazily via binary search on `file.line_starts` only when rendering diagnostics or LSP responses! |
| **`P-LSP-1`** | `caiman lsp` `completion`, `hover`, and `signatureHelp` latency on 50-package 100k-LOC workspace | **`p95 <= 15 ms`**, **`p99 <= 30 ms`** (warm `IdePackageCache`) | Split module-header signature extraction from function-body type checking so unchanged sibling functions inside the same `.cm` file skip body re-checking. |
| **`P-LSP-2`** | Auditor parity (`lsp_audit.rs` vs `caiman --audit --json` & `--emit-allocs`) | **`100%` exact set equality** (`0` false negatives on `Foreign`, `Classified` reveals, `ctx_detach`, or heap alloc sites) | Reject any duplicated heuristic scanner in `lsp_audit.rs`; call `audit::collect` and `allocs::analyze` directly on the checked HIR. |

- **Guarantees `G1..G8`:** `D6` never weakens any static check (`E0706` opaque encapsulation is enforced inside autocomplete itself so private fields are never suggested; `Classified[T]` values in fixtures are never echoed in hover/completion logs).

---

## 7. Open Owner Decisions (`O1..O4`)

| ID | Question | Options & Trade-Offs | Clear Recommendation | Reversal Trigger |
|---|---|---|---|---|
| **`O1`** | **UFCS free-function discovery on `x.` (`conn.pg_query_ctx` -> `pg_query_ctx(ctx, conn, ...)`):** Should dot-completion suggest compatible free functions from imported packages and rewrite them to prefix calls, or also add UFCS to the language grammar? | **(A) IDE/LSP rewrite only (`+0` grammar changes):** Typing `conn.` suggests `pg_query_ctx` and expands it to standard `pg_query_ctx(ctx, conn, ...)` on Tab/Enter. `.cm` files stay 100% explicit ("a line means what it says"), zero method-resolution ambiguity in the compiler.<br>**(B) Language-level UFCS (`conn.pg_query_ctx(...)` valid in `.cm`):** Shorter chaining, but introduces name-resolution ambiguity between struct fields, trait methods, and imported free functions (`SIMPLICITY_DOCTRINE.md` risk). | **Recommend Option A (IDE/LSP discovery + automatic prefix rewrite, `+0` grammar changes).** Gives Go/Rust/TypeScript-level dot discoverability while keeping `.cm` code explicit and unambiguous for auditors. | If blind-author trials show authors repeatedly writing `x.free_fn()` in plain text editors without LSP, evaluate restricted single-module UFCS post-v1. |
| **`O2`** | **Default visibility of Auditor Inlay Hints in `editors/vscode/`:** Which inlay hints should be on by default vs toggled by hotkey (`Alt+Shift+A` "Auditor Mode")? | **(A) Two-profile toggle (`Author` default vs `Auditor` hotkey):** `Author` mode shows concise inferred `let` types (on non-obvious calls), `Classified[T]` PII badges, and `0-alloc fused` / `heap alloc` loop badges; `Auditor` mode (`Alt+Shift+A`) turns on full call-site effect rows, `@wire` bitmask slots, capture modes, and `--audit` CodeLenses.<br>**(B) Everything always on:** Maximum information, visual clutter during rapid typing. | **Recommend Option A (`Author` clean defaults + 1-keystroke `Auditor` full xray mode, with PII badges always on in both).** Keeps daily coding crisp while giving auditors instant full-xray visibility. | Tune default hint toggles if user feedback prefers call-site effect badges on by default in `Author` mode. |
| **`O3`** | **`Span` memory layout in `parser.rs` (`16 B` eager `line:col` vs `8 B` byte-offset + line-table lookup):** | **(A) `8 B` `(start_byte: u32, end_byte: u32)` on AST nodes + `O(log Lines)` line-start table lookup at diagnostic/LSP boundary:** Smallest AST cache footprint (`0%` slowdown, likely slightly faster than `usize` line fields!).<br>**(B) `16 B` eager `(start_byte, end_byte, line, col, end_col)` on every token/AST node:** `O(1)` line read, `+8 B` per AST node. | **Recommend Option A (`8 B` byte-span + per-file `line_starts: Vec<u32>`).** Shrinks AST node size on 64-bit hosts while giving exact UTF-8 and LSP UTF-16 `(line, col)` in `< 20 ns` per lookup, guaranteeing `P-LSP-0`. | None needed; `line_starts` binary search is strictly smaller and faster in L1/L2 cache. |
| **`O4`** | **Editor packaging scope in v1 (`editors/vscode/` OpenVSX/VSIX vs multi-editor plugins):** | **(A) Ship zero-telemetry `editors/vscode/` (covers VS Code, Cursor, Antigravity, Windsurf, VSCodium) + documented 10-line native `caiman lsp` configs for Zed and Neovim `nvim-lspconfig`:** Covers >95% of developers/auditors with minimal maintenance.<br>**(B) Maintain custom JetBrains Kotlin + Zed Rust + Neovim Lua plugins simultaneously before v1.0:** High maintenance tax across 4 plugin ecosystems. | **Recommend Option A** for v1.0 (`editors/vscode/` + standard `caiman lsp --stdio` configs for Neovim/Zed). | Add a dedicated Zed extension manifest once `caiman` cuts its public `v0.1.0` binary release. |

---

## 8. Implementation Backlog Breakdown (Volley Relay `v1-ide-lsp-and-auditor-dx`)

| Relay ID | Slot | Size | Title & Primary Scope | `depends` | Blocking Criteria Summary (`<= 5`, Testable) |
|---|---|---|---|---|---|
| **`B-2537`** | `LSP-01` | `M` | Byte/column `Span` (`P-LSP-0 <= +1.0%` batch compile) & error-recovering `parse_for_ide` cursor holes (`ide_ast.rs`) | none | Exact `line:col` spans in `diag.rs`; `P-LSP-0 <= +1.0%` 100k-LOC compile instructions; `IdeDotHole`/`IdePathHole`/`IdeVariantHole`/`IdeFieldHole` recovery with `0` panics across 5,000 truncated corpus mutations; `+0` complexity ratchet. |
| **`B-2538`** | `LSP-02` | `M` | Type-directed completion engine (`ide_complete.rs`): next-missing `enum` `match` variants, `struct` fields, mode-aware methods & UFCS discovery | `B-2537`, `B-2492`, `B-2501`, `B-2528` | Unhandled `enum` `match` variants ranked `#1` in declaration order with payload binders + `caiman fix --fill-match`; `x.` ranks linear `R-OWN-7` close actions -> visible fields (`E0706` opaque-safe) -> `std/iter`/methods -> UFCS prefix rewrites; `caiman complete` + MCP `caiman_complete_at` pass 100-case golden suite. |
| **`B-2539`** | `LSP-03` | `M` | Incremental `caiman lsp` server (`stdio` JSON-RPC 2.0, `P-LSP-1` `p95 <= 15 ms` completion/hover, `dyn`->`@wire` jump-to-impl & quick-fix codeActions) | `B-2538`, `B-2531`, `B-2502`, `B-2504` | Native Rust LSP 3.17 (`0` Node/Python deps); `IdePackageCache` hits `p95 <= 15 ms` on 50-pkg 100k LOC; `hover`, `definition`, `implementation` (`dyn` -> `@wire` adapters), `references`, `rename`, `formatting`, and quick-fixes (`Fill match`, `Promote let->var`, `Add with Effects`, `Wrap in with`). |
| **`B-2540`** | `LSP-04` | `M` | Auditor DX lenses (`lsp_audit.rs`): live effect, `0`-alloc loop fusion, `@wire` lifetime & `Classified[T]` PII inlay hints, semantic tokens & `--audit` CodeLens | `B-2539`, `B-2493`, `B-2506` | Toggleable `Author`/`Auditor` inlay hints (`allocs.rs` `0`-alloc fused vs heap alloc, effects, captures, `@wire` lifetimes, `Classified[T]`/`personal:true` PII); semantic tokens for PII/resources/`@foreign`; `100%` parity (`P-LSP-2`) with `caiman --audit --json` & `--emit-allocs`. |
| **`B-2541`** | `LSP-05` | `S` | Terminal type-directed diagnostic fix-its, zero-telemetry `editors/vscode/` extension & `docs/spec/CAIMAN_LSP (new spec)` | `B-2538`, `B-2540` | `E0505`/`E0506` print missing enum variants; `E0706` prints public accessors of opaque types; `E1401`/`E1402` rank top-3 type-matched candidates; `editors/vscode/` + `CAIMAN_LSP spec` + `lsp_golden_ux.rs` pass `publish_audit.sh` (`TOTAL=0`) and Tier-1 gates. |
