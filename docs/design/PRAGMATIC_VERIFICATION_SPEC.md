# Pragmatic Verification & Zero-Bloat MIR Specs

Status: draft
Area: design
Covers: prototype/src/mir_opt.rs, prototype/src/mir_lower.rs, prototype/src/cgen_mir.rs, prototype/src/pkg.rs, prototype/src/audit.rs, std/acl.cm, std/caiman.toml, tools/matrix_gen.py, docs/spec/CHECK_PRIMITIVES.md, docs/spec/LANG_AUDIT.md, docs/spec/PACKAGES.md

Written: 2026-12-21. Supersedes nothing. Aligns with `DECISIONS.md` (`41.2`, `41.7`, `66.1`, `66.2`, `103.32`, `103.35`, `103.54`, `106.139`, `117.341`, `117.343`, `117.352`, `117.539`), `docs/design/ARCHITECTURE.md`, `docs/design/COMPILER_ARCH.md`, and `docs/design/SIMPLICITY_DOCTRINE.md`.

---

## 1. Context, Non-Goals & Hard Budgets (Set Before Start)

Dependently typed systems languages with embedded proof assistants (such as Rattle / `AnTT`, Lean, or SMT-backed Rust verifiers like Verus and Flux, surveyed in `docs/research/RESEARCH_SURVEY.md` `T26`) prove functional contracts (`requires` / `ensures`) at compile time and strip runtime bounds checks when proofs discharge.

Caiman **explicitly rejects** adding dependent types, theorem provers, SMT solvers, or default mutation-compilation loops to `caiman build` and `caiman test`:

1. **Compile-speed and memory identity:** `docs/design/COMPILER_ARCH.md` §2 sets a 100,000-line clean-build budget of ~31 s serial (6–10 s parallel), with front-end parse + check measured at **0.38 s** (3.6 us/line) and MIR lowering + local passes budgeted at **1.0 s**. Proof search and SMT solving introduce super-linear / exponential worst cases and multi-gigabyte memory footprints incompatible with Go-class build loops on a shared 48 GiB machine.
2. **Domain mismatch:** For Caiman's primary audience (`docs/design/AUTOMATED_DECISIONS.md` Part B: W1 high-throughput web/API services, W2 streaming/data services, W3 storage/brokers), production incidents are dominated by partial disk writes, network reordering, non-idempotent retries, leaked handles on cancellation, unbounded request memory, and PII leaks — properties governed by Caiman's G1–G7 guarantees and deterministic seeded fault simulation (`CAIMAN_SEED`), not pure timeless register logic.
3. **Concept budget:** `docs/design/SIMPLICITY_DOCTRINE.md` §6 caps reserved keywords at 35 and requires progressive Layer 0–4 disclosure without lifetime or proof annotations.

### Hard Budgets (Frozen Before Any Implementation Lane)

| Dimension | Hard Ceiling | How Measured |
|---|---|---|
| Surface syntax | **0 new keywords, 0 new contextual words, 0 proof annotations** | `tools/complexity_ratchet.py` |
| Front-end + MIR compile cost | **`<= +5%` instructions** on `caiman-proto --time-front` and MIR lowering/opt over `gen.py` 100k lines | Paired instruction count before/after |
| Compiler memory per function | **`O(locals + blocks)` scratch (`<= 64 KiB` peak per function), freed on function exit**; 0 global solver state | Per-function local vectors in `mir_opt.rs` and `pkg.rs` |
| Normal `build` / `test` overhead of audit & hollow-test tooling | **0 ms and 0 bytes** (`--audit --diff` and `tools/matrix_gen.py` run out-of-band, never in `build` or default `test`) | CLI path separation |

Instead of theorem proving, Caiman captures four high-leverage, zero-bloat capabilities (`PV-1` to `PV-4`) on top of mechanisms already half-built in the repository.

---

## 2. Spec `PV-1`: Multi-Byte Window & Allocation-Bound Check Elimination on MIR

### 2.1 Problem & Baseline

- Lane 062 measured a **14.30% instruction ceiling** (`checks-off` mean across K1–K4a; bounds-only ceiling `-2.8%` K1, `-11.8%` K2, `-14.1%` K4a; `docs/spec/CHECK_PRIMITIVES.md` §6).
- Lane 139 built `mir_opt::eliminate_checks` (`prototype/src/mir_opt.rs`), a 315-line function-local forward must-analysis. Today it has three structural gaps:
  1. **Disconnected from C builds:** Default `--run-c` still uses the legacy AST emitter (`prototype/src/cgen.rs`). `eliminate_checks` affects compiled binaries only after `--from-mir` stage 2 (`a3-s2-mir-c-stage2` / `B-350`) reaches parity.
  2. **1-byte reads only (`n: None`):** `prototype/src/mir_opt.rs` only removes `Check::Bounds` when `n: None` (`bytes_get`, `bytes_set`). Multi-byte wire accessors (`bytes_get_be`, `bytes_put_be`, and lane 435's `bytes_get_i8`, `bytes_get_u16`, `bytes_get_u32`, `bytes_get_u64`) are not split into `Check::Bounds` in `prototype/src/mir_lower.rs`, so Kafka/HTTP header parsers pay a bounds check on every field even right after `if pos + 16 <= bytes_len(buf)`.
  3. **`bytes_new(n)` length ignored:** `Info::len_of` only recognizes `bytes_len(b)`, missing buffers freshly allocated with `bytes_new(n)` (which leaves K1's `bytes_get(bm, j)` unproved under `while j < nbytes`).

### 2.2 Technical Design

1. **MIR Lowering Split (`prototype/src/mir_lower.rs`, `prototype/src/mir_exec.rs`, `prototype/src/cgen_mir.rs`):**
   - Split fixed-width byte readers/writers into an explicit `StmtKind::Check(Check::Bounds { op: BoundsOp::Get | BoundsOp::Set, buf, idx, n: Some(width_op) })` followed by an `.unchecked` builtin call:
     - `bytes_get_i8`: `width = 1`
     - `bytes_get_u16`: `width = 2`
     - `bytes_get_u32`: `width = 4`
     - `bytes_get_u64`: `width = 8`
     - `bytes_get_be(b, idx, w)` / `bytes_put_be(b, idx, w, v)` when `w` is an integer literal in `1..=8`: `width = w` (dynamic non-literal `w` keeps its width-plus-bounds check so error ordering between invalid width and out-of-range index never changes).
   - `mir_exec.rs` retains its internal assertion (`internal: unchecked operation failed: bytes index out of range`) on `.unchecked` multi-byte operations so any unsound deletion fails `mir_diff` immediately.

2. **Constant-Window Guard Facts (`prototype/src/mir_opt.rs`):**
   - Extend `Def` with `Def::NewBytes(LocalId)` and `Def::NewBytesConst(i64)` for `bytes_new(n)` when `nonneg(n)` holds. Update `Info::len_of(h)` and add `Info::has_min_len(b, rhs)` so a `stable(b)` buffer allocated by `bytes_new(n)` satisfies bounds bounded by `n` (since `stable(b)` already guarantees `b` never shrinks, is never moved, and is never `TakeVar`ed).
   - Generalize per-block `Facts` from `(LocalId, Rhs)` (`x < rhs`) to `(LocalId, i64, Rhs)` representing **`x + c <= rhs`** with constant `1 <= c <= 64`:
     - An existing strict guard `x < y` seeds `(x, 1, Local(y))` (`x + 1 <= y`).
     - A window guard `t <= len` (true edge of `<=`, false edge of `>`) or `t < len` (seeding `c + 1`) where `t` has single definition `x + K` (`1 <= K <= 63`, evaluated in the same block with its own `Check(Overflow)` before the branch) seeds `(x, K, Local(len))` (or `K + 1` for `<`).
     - Equivalently, `x <= d` where `d` has single definition `len - K` (`K >= 1`, evaluated with `Check(Overflow)` and `nonneg(d)` or `K <= len` guarded) seeds `(x, K, Local(len))`.
   - **Overflow Soundness Premise (`K3-W1`):** Because Caiman's `Int` addition `x + K` executes `Check(Overflow)` *before* producing `t`, reaching the true edge of `t <= len` guarantees mathematical (unwrapped) `x + K <= len`. A backend or mode must never delete the `Check(Overflow)` of `x + K` unless `x <= MAX - K` is independently proved before `t`.
   - **Deletion Rule:** Delete `Check::Bounds { op: Get | Set, buf: b, idx: pos, n }` with required byte span `w` (`w = 1` when `n == None`, `w = k` when `n == Some(Const(Int(k)))` for `1 <= k <= 8`) iff:
     1. `info.nonneg[pos]` (or `pos` is a non-negative `Const`),
     2. `info.stable(b)`, and
     3. for `Get` (or `Set` inside existing `len`, `w >= 1`): `facts` holds `(base, c, rhs)` where `pos == base + off` (`0 <= off < c`), `c - off >= w`, and `rhs` denotes `len(b)` (`len_of` or `NewBytes` bound).
   - **Tick Accounting (`Rule T-1`):** Deleted check `ticks` carry forward to the next `Stmt` or block terminator exactly as lane 139 does (`docs/spec/CHECK_PRIMITIVES.md` §8).

### 2.3 Acceptance & Reversal Trigger

- **Sequencing:** Implemented after `a3-s2-mir-c-stage2` (`B-350` parity), then measured under `B-223`.
- **Blocking Criteria (max 5):**
  1. Multi-byte readers (`bytes_get_i8/u16/u32/u64`, constant-width `bytes_get_be`/`bytes_put_be`) lower to `Check(Bounds, n: Some(w))` + `.unchecked` and agree 3-way (AST interpreter, `--run-mir` at `CAIMAN_MIR_OPT=0/1`, `--run-c --from-mir` under ASan+UBSan) on all in-range, off-by-one, negative, and `i64::MAX` overflow-guard edges.
  2. Window guard `if pos + 16 <= bytes_len(b)` eliminates all four `Check(Bounds)` statements for reads at `pos`, `pos + 4`, `pos + 8`, `pos + 12` (`--mir-stats` `removed_bounds == 4`), and `bytes_new(n)` eliminates K1's bitmap bounds check (`removed_bounds >= 1` on `bench/kernels/k1/kernel.cm`).
  3. Soundness negative pins (`K3-W`): `TakeVar`, `bytes_clear`, reassigned buffer, `w > K` (`pos + 12` under a `+ 14` guard for `u32`), and `pos = Int::MAX - 2` all retain their checks or panic identically across engines; off-by-one mutant (`c - off >= w - 1`) is killed by `mir_check_tests`.
  4. Rule `T-1` operation counts (`CAIMAN_OPS=1`) and compile-time budget (`<= +5%` front+MIR instructions on `gen.py` 100k) hold.
- **Reversal Trigger:** If `eliminate_checks` exceeds `+5%` front+MIR instructions on `gen.py` 100k or requires super-linear state per block, cap `Facts` length at 16 entries per block (dropping oldest facts conservatively: keeping a check is always sound).

---

## 3. Spec `PV-2`: Zero-Cost Unforgeable Proof Witnesses via `opaque`

### 3.1 Problem

In Rattle, sensitive functions require a mathematical proof obligation (`requires`). In Caiman's simplicity model, the idiomatic zero-cost equivalent is an **unforgeable witness value** (*"parse, don't validate"*): a value of an `opaque` type (`docs/spec/PACKAGES.md`, lane 539 `DECISIONS 117.539`, error `E0706`) that can only be constructed by the package function that enforces the invariant.

Today `std/acl.cm` defines `Principal`, `Granted`, and `Approval`, but `prototype/tests/acl_341.rs` pins two security limits (`B-983`, `B-1063`, `B-492`, `B-1906`, `B-1966`):
1. Any external package (or AI agent generating application code) can write `Granted { ... }` or `Principal { id: 10, roles: 3 }` via a struct literal, bypassing `acl_authorize` and `acl_tab_find`.
2. `std/caiman.toml` cannot list `opaque = ["Principal", "Granted"]` yet because `E1506` in `prototype/src/pkg.rs` checks manifest `opaque` names only against the `.cm` files loaded by the current entry point (`B-1966`): any program importing `std.data` without `std.acl` fails with `E1506`.
3. `B-1906` notes that making `Approval` opaque would require 5 getter functions, exceeding the 3-getter threshold of `DECISIONS 116.157 V3`.

### 3.2 Technical Design & Recommended Ruling

1. **Whole-Package `opaque` / `aggregates` Validation (`B-1966`, Stream `E1` lane `E1.1.2`):**
   - When `pkg.rs` validates `opaque` and `aggregates` (and `exposes`) for a loaded manifest directory `D`, if a listed type name is not in the currently loaded files of `D`, lazily scan top-level type declarations of the unloaded `.cm` files belonging directly to `D` (excluding child directories that own their own `caiman.toml`).
   - Do **not** pull unloaded `std` modules into HIR/typechecking/codegen: only confirm declaration existence and kind (`struct` / `enum`) for `E1506`. Compile-time and memory cost on programs not importing `std.acl`: one directory listing + lightweight lexer/top-level scan of unloaded files only when `opaque`/`exposes` has unresolved names (`< 1 ms`, `0` extra AST/MIR nodes).

2. **Witness vs. Audit-Record Split in `std/acl` (`B-1906`, Stream `E1`):**
   - **Options considered for `std/acl`:**
     - *Option 1 (All three opaque):* Make `Principal`, `Granted`, and `Approval` opaque. Requires 5 getters on `Approval` (violates `116.157 V3`) and breaks pure log deserialization ergonomics without adding security (an `Approval` is already verified by `acl_sod_check` against the audit log).
     - *Option 2 (Sub-package `std/acl/caiman.toml`):* Move `acl.cm` into `std/acl/`. Breaks existing `import std.acl;` paths across tests and docs.
     - *Option 3 (Recommended — Witness Split in `std/caiman.toml`):*
       - Add `opaque = ["Principal", "Granted"]` to `std/caiman.toml` once `B-1966` lands.
       - Expose at most 3 `borrow` readers across both types (`acl_principal_id(borrow Principal): Int`, `acl_principal_roles(borrow Principal): Int`, `acl_granted_perm(borrow Granted): Int`), staying strictly within `116.157 V3`.
       - Keep `Approval` a plain transparent struct: separation-of-duties security rests on `acl_sod_check` verifying two distinct authenticated records in the SHA-256 audit log, not on hiding `Approval`'s fields.
       - Migrate tracked default-package tests that construct literal `Principal`/`Granted` fixtures to call `acl_tab_add` / `acl_tab_find` and `acl_authorize`, and flip `acl_341_pkg/forge` and `acl_341_pkg/forge_principal` in `prototype/tests/acl_341.rs` from `ok` to `E0706`, updating `docs/spec/STD_ACL.md` §1.
   - **Runtime & Memory Cost:** **0 bytes, 0 instructions.** `Principal` and `Granted` compile to the exact same unboxed C structs.
   - **Reversal Trigger:** If any stdlib or application API needs to pass a pre-verified separation-of-duties proof across layers without re-reading the audit log, return a zero-getter opaque `VerifiedSod` token from `acl_sod_check` rather than making `Approval` opaque.

---

## 4. Spec `PV-3`: Trust-Boundary Delta (`--audit --diff`) & Syntactic Hollow-Unit Guard

### 4.1 Part A — `caiman-proto --audit --diff <base.json>` (`B-2289`)

**Goal:** Enable Rattle's core human-in-the-loop workflow — *AI agents write implementation volume; humans review a tiny, machine-checked trust boundary* — without proof overhead. Completes the deferred item in `docs/spec/LANG_AUDIT.md` §4 (*"A diff of two audits for change control"*).

**CLI & Schema (`prototype/src/audit.rs`, `docs/spec/LANG_AUDIT.md`):**
```
caiman-proto --audit --diff <base.json> [--json] [--fail-on-widening] [--check-peers FILE] <file.cm>
```
- `<base.json>` is a `caiman-audit/1` JSON file previously produced by `caiman-proto --audit --json <file.cm>`.
- Compares the semantic trust surface (ignoring line-number shifts!) keyed by `(package, function)` or declaration identity, emitting deterministic sorted rows prefixed with `audit-diff:`:
  - `audit-diff: fn-effects <pkg> <fn> pub=<yes|no> added=<E1,E2> removed=<E3|none>` (emitted whenever `added` is non-empty on any `pub=yes` or manifest-exposed function, or when a new exposed function carries effects).
  - `audit-diff: foreign <added|removed|changed> <pkg> <signature-and-reason>` (any new `@foreign` item or changed `blocking` / `reason` / library section).
  - `audit-diff: peer <added|widened|removed> <pkg> <fn> kind=<connect|listen|other> host=<h> port=<p>` (`widened` when a literal `host:port` becomes `dynamic`).
  - `audit-diff: marker <added|removed> <pkg> <fn> idempotent=yes` (new claimed idempotency).
  - `audit-diff: sensitive <added|removed> kind=<discard|reveal|compare|auditchan|claim-std> <pkg> <fn>` (count delta per `(kind, pkg, fn)` so pure line-number edits produce **0 diff lines**).
  - `audit-diff: summary widened=<n> narrowed=<n> status=<UNCHANGED|NARROWED|WIDENED>`
- With `--json`, emits `{"added_or_widened": [...], "narrowed": [...], "schema": "caiman-audit-diff/1", "status": "...", "summary": {...}}` with sorted keys, no timestamps, and no absolute paths.
- **Exit codes:**
  - `0`: compilation succeeded (and `--check-peers` passed if given), and either `--fail-on-widening` was not set or `widened == 0`.
  - `1`: target program failed to compile, `--check-peers` failed, or `--fail-on-widening` was set and `widened > 0`.
  - `2`: usage error, unreadable `<base.json>`, invalid JSON, or `schema != "caiman-audit/1"`.
- **Prerequisite:** Sequenced after `A3.3.4` (`B-1361`: `audit.rs` runs `resolve_param_variants` like the other front-end commands) and `d3-b1-audit-tool` (`D3.1.1`..`D3.1.4`).

### 4.2 Part B — Syntactic Hollow-Unit Guard in `tools/matrix_gen.py` (`B-2290`, closing `B-815`)

**Goal:** Catch tautological / no-op assertions written by AI agents to satisfy `DECISIONS 103.54` (`tests=` / `examples` cells) at **zero compile/test runtime cost** (explicitly rejecting default mutation builds in `caiman test`).

**Rules added to `hollow_unit` in `tools/matrix_gen.py`:**
A `test` unit remains hollow (fills **0** coverage matrix cells and increments `hollow units:`) if it has no resource/panic assertion and every reachable `check <expr>;` falls into any of:
1. **Constant-only expression** (existing lane 147 rule: `check true;`, `check 1 == 1;`).
2. **Reflexive comparison:** `check <A> <op> <A>;` where `<op>` is `==`, `<=`, or `>=` and `<A>` has identical normalized token sequence on both sides (stripping redundant outer parentheses/whitespace, e.g., `check f(1) == f(1);` or `check (x + 1) == x + 1;`). *Exception:* Float `NaN` inequality (`!=`) is not reflexive and is not flagged.
3. **Constant short-circuit truth:** `check true || <B>;` or `check <B> || true;`.
4. **Dead literal branch:** any `check` nested inside `if false { ... }` (and not in an `else` branch).
5. **Single-assignment alias tautology:** `let v = <E>;` (where `v` is not `var` and not shadowed before the `check`) followed by `check v == <E>;` (covering `let x = 1; check x == 1;` and `let r = f(1); check r == f(1);`).

**Budget & Rollout:** Pure Python token-stream pass in `tools/matrix_gen.py` (`< 50 ms` across all indexed units; `0 ms` in `caiman test`). Before enabling, scan `prototype/tests/` and fix any pre-existing unit newly flagged so `tools/matrix_baseline.json` stays empty.

---

## 5. Spec `PV-4`: External Agent Authoring Skill & Blind-Author A/B Gate (`B-2291`, `B-470`)

### 5.1 Problem

`.claude/skills/` holds internal compiler-pipeline skills (`verify`, `stream`, `mechanism-study`, `pattern-analysis`, `pipeline-operator`) and is protected under `[all]` in `tools/protected_paths.txt`. External developers and AI coding agents writing `.cm` services have `docs/spec/LANGUAGE_GUIDE.md` (1,136 lines) and `docs/recipes/`, but no compact, drop-in authoring **SKILL** document tailored to LLM context windows warning against Rust/Go/TypeScript habits that trigger Caiman checker errors.

### 5.2 Technical Design

1. **Deliverable Location:** Create a user-facing authoring guide `docs/<authoring-skill>.md` under `docs/` (mapped under `USER-FACING` in `DOCS_MAP.md`, outside `.claude/` so standard doc lanes can update and test it; packaged as `skills/<lang>/SKILL.md` in public release archives after the public cut `L11`).
2. **Hard Size Cap:** At most **220 lines / 2,200 words** so agents load it whole with minimal token overhead, and every code snippet in the file is extracted and compiled in CI by a doc-snippet check (like `tools/check_recipes.py`).
3. **Required Sections:**
   - **Layer 0–3 vs. Layer 4 split:** Plain types (`Int`, `Float`, `Str`, `Bool`, `Option`, `Result` of plain payloads, structs/enums) are value-like and never move; ownership rules apply only to `Bytes`, `Vec`, `unique type`, `resource type`, handles, and `arena`.
   - **Top 10 Rust/Go/TS Habits That Fail in Caiman (Error -> Idiom table):**
     1. `E0118` call-scoped alias rule (`f(w, read(w))` when `f` mutates `w` -> bind `let n = read(w); f(w, n);` first).
     2. `E0119` owned `Bytes` / unique temporary live across a `Suspend` call.
     3. Parameter modes (`read`/`borrow` default vs `var` in-place mutation vs `own` consumption, aligned with `B-614` / `DECISIONS 118.71`).
     4. `E0103`–`E0105` second-class borrows (never stored in structs, channels, or returned without a named parameter source).
     5. `E0107` / `E0805` linear `resource type` closure (`with f = open()? { ... }` or explicit `close` + shielded `on_unwind`).
     6. `E0201`–`E0203` lexical `arena a budget N { ... }` escape and `@region` bounds.
     7. `E0706` `opaque` witness construction (`Principal`, `Granted` come from package constructors, never struct literals).
     8. Pattern matching: `x is Some(v)` / `x is not Ok(v)` (never `if let` or `let else`), and `Result[E, T]` puts error `E` **first**.
     9. `E0301` effect declarations: inferred on private functions and `main`, explicit `with Disk, Net, ...` on `pub` / `exposes` boundaries.
     10. `W/E1601`–`E1605` size & cognitive-complexity caps (keep functions `<= 60` logical lines, nesting `<= 4`, params `<= 6`, cognitive `<= 15`).
   - **Agent Verification Loop:** Run `caiman-proto --diagnostics=json <file.cm>`, write non-hollow `test` / `examples` covering empty/min/max/malformed/compile-fail (`DECISIONS 103.54`), run `CAIMAN_SEED=<n>` on concurrent/I/O code, and run `caiman-proto --audit --diff <base.json>` on multi-file changes.

4. **Pre-Registered Blind-Author A/B Evaluation (tied to `B-470`):**
   - Before marking `B-2291` validated, run a paired evaluation on **6 novel tasks** (not copied from `docs/recipes/`): (T1) binary frame parser with window guards, (T2) file atomic-replace recovery with linear resource cleanup, (T3) 2-riverflow bounded channel pipeline under cancellation, (T4) multi-package service consuming an `opaque` ACL witness, (T5) arena-budgeted JSON row filter, (T6) HTTP/REST handler with `Classified[Str]` audit discipline.
   - **Bars set before running:** Treatment (`SKILL` + `--diagnostics=json`) achieves `>= 5/6` passing tasks within `<= 2` compile-fix rounds, reduces median round-1 compile errors by `>= 50%` against the guide-only baseline, and produces **0** hollow units under `PV-3B`.

---

## 6. Traceability to Backlog & Streams

| Spec | Backlog IDs | Target Stream & Lane | Depends On |
|---|---|---|---|
| `PV-1` Multi-byte window & `bytes_new` MIR check elimination | `B-2288` (unblocks `B-223`) | `a3-s2-mir-c-stage2` (`A3.S2.6`, after `A3.S2.1`..`A3.S2.5`) | `B-350` (`--from-mir` stage 2 parity) |
| `PV-2` Whole-package `opaque` + `std/acl` unforgeable witnesses | `B-1966`, `B-1906`, `B-492` | `e1-b1-language-engine` (`E1.1.2` -> `E1.1.6`) | `E1.1.2` (`B-1966`) before `B-1906` |
| `PV-3A` Trust-boundary delta `caiman-proto --audit --diff` | `B-2289` | `d3-b1-audit-tool` (`D3.1.5`, after `D3.1.1`..`D3.1.4`) | `B-1361` (`A3.3.4`) and `D3.1.4` |
| `PV-3B` Syntactic hollow-unit guard in `tools/matrix_gen.py` | `B-2290` (closes `B-815`) | `c6-b1-test-tooling` (`C6.1.7`) | None (`tools/matrix_gen.py` only) |
| `PV-4` External AI authoring skill & blind-author A/B run | `B-2291` (feeds `B-470`) | `d2-b1-language-guide` (`D2.1.7`) | `B-614` (`DECISIONS 118.71` mode spelling) for final publish |
