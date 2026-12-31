# Caiman Authoring Skill (AI Agents & Systems Developers)

Status: draft
Area: tooling-devex
Covers: docs/spec/CORE_CALCULUS.md, docs/spec/ERROR_CODES.md, std/

Practical guide for writing valid Caiman (`.cm`) programs on the current `caiman-proto` prototype and preparing for `DX-0.1`. This file is exposed as MCP resource `caiman://skill/author` (`docs/design/SELF_DOCUMENTED_DX_AND_MCP_SPEC.md`).

> **Prototype status:** `caiman-proto` is the Rust prototype compiler/interpreter/C-emitter. Check both engines when possible, keep all claims factual (`DECISIONS.md` 62.3), and note that `B-614` (`DECISIONS.md` 118.71) will later flip unmarked parameters to `read` by default; until `B-614` lands, follow the current prototype syntax below.

---

## 1. Core Identity Rules (Never Bypass — `DECISIONS.md` 103.26)

Caiman gives Scala/Haskell-style expressiveness at native C cost with no JVM and no tracing GC:
1. **Type-based dispatch:** `enum` with payloads and exhaustive `match` (compiles to tag switches, no boxing); `sealed trait` + exhaustive `match` and checked downcast (`dyn Trait` over closed worlds).
2. **Function registry / dispatch tables:** `Registry[K, F]` of effect-typed function values (`const` dense tables compile to direct calls).
3. **Explicit dynamic dispatch:** `dyn Trait` with visible indirection, devirtualized within closed package worlds.
4. **Strict by default (`103.24`):** Values are strict; memory is governed by reference counting, `unique`, `borrow`, linear `resource type`, and `arena` regions (`G1`).

---

## 2. Ownership & Parameter Modes (Current Prototype Syntax)

| Mode | Meaning | When to write | Key error codes |
|---|---|---|---|
| *(unmarked)* / `own` | Immutable, reference-counted (`own`) for plain types; **moves** `unique` types (`Bytes`, `Vec[T]`, `unique type`) | Returning, storing in structs, or moving ownership across channels/riverflows | `E0102` (use after move), `E0106` (mode mismatch) |
| `borrow` | Second-class non-owning read view; zero refcount change | Reading `Bytes`, `Str`, structs, or resources without moving (`fn len(b: borrow Bytes): Int`) | `E0103` (borrow escapes), `E0104` (returned borrow source not named), `E0105` (borrow in field/type arg), `E0118` (mutated while borrowed) |
| `var` | Mutable caller binding (`var x = ...; f(x)`) | Mutating `Bytes` (`bytes_push`, `io_w_*`) or replacing a variable in-place | `E0112` (assign to non-var), `E0113` (mutating builtin on non-var), `E0111` (disallowed `var` element) |
| `unique` | Single-owner non-copied value (`Bytes`, `Vec[T]`, `unique type`) | Large owned buffers, `Vec`, types that must move instead of retain | `E0102` (use after move), `E0110` (field read is borrow, destructure to move), `E0119` (held across `Suspend`) |

**Common pitfalls & fixes:**
- **Reading without moving:** Pass `b: borrow Bytes` instead of `b: Bytes` if the caller still needs `b` after the call (`E0102`).
- **Returning a borrow:** Name the source parameter in the return type: `fn head(b: borrow Bytes): borrow[b] Byte` (`E0104`).
- **Aliasing while mutating (`E0118`):** Never pass the same `Bytes` or `Cell` holder as both a `borrow` argument and a `var` / moving argument in the same call or comparison.
- **Suspending with owned temporaries (`E0119`):** Bind owned values (`Bytes`, `Vec`, `Result` holding owned data) with `let` before an expression that calls `Suspend` (`recv`, `send`, `tcp_read`).

---

## 3. Arenas Without Lifetime Annotations (`arena a { ... }`)

Use `arena` for fast batch allocations freed together on every block exit (`return`, `?`, cancel, panic):

```text
arena a budget 4096 {
    let buf = bytes_new_in(a, 128);
    let node = Node.new_in(a, label: "ok");
    bytes_len(buf)   // returns Int (plain value, does not mention @a)
}
```

- Region values have type `T@a` (the `@a` is inferred inside the block).
- **Never** write `arena` or `T@a` in a function signature (`E0203`), never return or store `T@a` outside the `arena a { ... }` block (`E0202`), and never store an inner-arena value inside an outer-arena `Cell` (`E0204`).
- To mutate an arena object's field, declare the field as `Cell[T]` and mutate via `.set(...)` (`R-REG-5`).
- Resources (`File`, `Db`, `TlsSession`) cannot live in an arena (`E0205`).

---

## 4. Effects (`with`) & Concurrency (`Riverflows`, Channels)

- **Public functions (`pub fn`)** MUST declare all effects in a `with` clause: `Net`, `Disk`, `Clock`, `Rand`, `Suspend`, `Spawn`, `Foreign[Lib]` (`R-EFF-2`, `E0301`). Private functions infer effects when `with` is omitted.
- **Concurrency:** Start work with `spawn f(args)` (adds callee's effects + `Spawn`, except `Suspend`). Communicate via bounded typed channels (`channel(cap, OverflowPolicy)`). Never send `dyn`, handles, or `Raw` (`E0403`).
- **Time & Network:** `tcp_connect`, `tcp_read`, `tcp_write`, `tcp_accept` carry `with Net, Suspend`. File operations carry `with Disk`.

---

## 5. Errors (`Result[E, T]` + `?`) & Linear Resources (`with x = ...`)

- Define domain error enums with `impl Error for MyError { code: "...", retryable: false, personal: false }` (`E0501`).
- Propagate with `?` inside `Result`-returning functions (`E0502`), never discard a `Result` (`E0504` — handle it or write `discard` only for non-resource non-`Result` values if intentional).
- **Linear resources (`E0107`):** Always close resources (`File`, `Conn`, `Db`, `TlsSession`) on every exit path, preferably using lexical `with`:
  ```text
  with f = file_open_read(path)? {
      Ok(file_size(f)?)
  }
  ```
- **Packages & FFI:** Cross-package types marked `opaque` or `aggregates` in `caiman.toml` cannot have fields read or literals constructed outside their package (`E0706`). `@foreign(lib: X, reason: "...")` requires `[foreign.X]` in `caiman.toml` and `with Foreign[X]` (`E0301`, `E0707`, `E1502`, `E1505`).

---

## 6. Agent Verification Loop (CLI & `caiman mcp`)

1. **Type & ownership check with structured JSON diagnostics:**
   - Prototype CLI: `caiman-proto --diagnostics=json <file.cm>` (also `--emit-c --diagnostics=json <file.cm>` to verify C lowering without executing).
   - Planned `DX-0.1`: `caiman check --diagnostics=json <file.cm>` or MCP tool `caiman_check`.
2. **Decode errors:**
   - Look up `code` + `rule` (`docs/spec/ERROR_CODES.md`), `caiman explain <CODE>`, or MCP `caiman_explain_error`.
3. **Pattern cleanup (`--advise`):**
   - Run `caiman-proto --advise <file.cm>` to catch `manual_try` (replace boilerplate `match` with `?`), `state_never_built`, `state_wildcard`, and `type_code` (use `enum` + `match` instead of integer/string tag fields).
4. **Deterministic concurrency simulation (`--seed`):**
   - Run `caiman-proto --seed 42 --loss 0.1 --max-delay 3 <file.cm>` (or MCP `caiman_test_sim`) to reproduce scheduling interleavings and verify identical `trace-hash:` across runs.
5. **Compliance evidence (`--audit`):**
   - Run `caiman-proto --audit --json <file.cm>` (or `--check-peers peers.txt`) to inspect every effect, network peer, `@foreign` call, `discard`, classified reveal, and dropping audit channel. Planned `DX-0.1` adds `--audit --diff` / MCP `caiman_audit_diff` to diff compliance impact between edits.
