# Self-Documented DX (`DX-0.1`), `caiman index`, and Native `caiman mcp`

Status: draft
Area: tooling-devex
Covers: prototype/src/doc.rs, prototype/src/diag.rs, prototype/src/audit.rs, prototype/src/advise.rs, docs/design/FRONT_END_DESIGN.md, site/data/caiman-index.json

Proposed design for `DX-0.1`, pending owner confirmation in `DECISIONS.md` (draft decision entry in section 6). Relies on `docs/spec/CAIMAN_INDEX_SCHEMA.md` for the wire schema and `docs/design/CAIMAN_AUTHOR_SKILL.md` for agent authoring guidance.

**Current honesty & limits:** Caiman is a prototype toolchain (`caiman-proto` in Rust). Tier 1 native evidence exists for `aarch64-macos` and `aarch64-linux-gnu`; `x86_64-linux-gnu` waits on item P4 (`docs/plans/VERIFICATION_PLAN.md` section 2.5, `DECISIONS.md` 118.64). Nothing in this document claims runtime performance beyond measured intervals (`DECISIONS.md` 62.3).

---

## 1. Prototype Today (`caiman-proto`) vs Planned `DX-0.1` (`caiman`)

`docs/design/FRONT_END_DESIGN.md` defines the nine-command `caiman` binary as a thin front end over `caiman-proto`. `DX-0.1` extends that surface with self-documentation, instant terminal lookup, and a zero-dependency native MCP server so humans and AI coding agents read the exact same compiler-derived truth.

| Capability | Implemented today (`caiman-proto`) | Planned `DX-0.1` (`caiman`) | Source of truth |
|---|---|---|---|
| Machine diagnostics | `--diagnostics=json` (`schema: 1` JSON on stderr) | `caiman check --diagnostics=json` (and `caiman mcp` `caiman_check`) | `prototype/src/diag.rs`, `docs/spec/DIAGNOSTICS_JSON.md` |
| Package / std docs | `caiman-proto doc <file.cm>` (exposed `fn`s, `///`, `examples`) | `caiman index --json` (all modules, types, effects, `CORE_MAP.json`, errors) | `prototype/src/doc.rs` + AST/checker + `CORE_MAP.json` |
| Deterministic sim | `caiman-proto --seed N [--loss P --max-delay K --max-skew S --torn] <file.cm>` | `caiman sim --seed N ...` + MCP `caiman_test_sim` | `prototype/src/main.rs`, `prototype/src/interp.rs` |
| Compliance audit | `caiman-proto --audit [--json] [--include-std-fns] [--check-peers FILE] <file.cm>`, `--foreign-audit` | `caiman report audit --json` + `caiman --audit --diff <base> <head>` + MCP `caiman_audit_diff` | `prototype/src/audit.rs`, `docs/spec/LANG_AUDIT.md` |
| Pattern advisor | `caiman-proto --advise [--all] <file.cm>...` (`manual_try`, `state_never_built`, `state_wildcard`, `type_code`) | Included in `caiman-index.json` `advise_rules[]` and `caiman explain` | `prototype/src/advise.rs` |
| Error lookup | Text table only (`docs/spec/ERROR_CODES.md`) | `caiman explain <CODE>` + MCP `caiman_explain_error` | Embedded compiled index (`caiman-index.json`) |
| Type/effect search | None | `caiman search <QUERY>` + MCP `caiman_search_std` | Embedded compiled index (`caiman-index.json`) |
| Cursor type/mode inspection | None | MCP `caiman_type_at` (AST + `types.rs` + `checker.rs` span table) | `prototype/src/types.rs`, `prototype/src/checker.rs` |
| Agent integration | Manual CLI calls | `caiman mcp` (`stdio` JSON-RPC 2.0, zero Node/Python deps) + `caiman://skill/author` | Rust `caiman` binary |

---

## 2. Single-Source-of-Truth Indexer: `caiman index --json`

### 2.1 Why the Compiler Emits the Index
Hand-maintained docs drift from the compiler (`prototype/src/checker.rs`, `prototype/src/types.rs`, `prototype/src/pkg.rs`, `std/**/*.cm`, `CORE_MAP.json`). `caiman index --json` generates the canonical `caiman-index.json` directly from compiler internals so the static docs site, CLI `explain`/`search`, and `caiman mcp` share one schema (`docs/spec/CAIMAN_INDEX_SCHEMA.md`, `format: "caiman-index/1"`).

### 2.2 Invocation & Flags
```text
caiman index --json [--js-wrap] [--out <path>] [--std-root <dir>]
```
- `--json`: writes deterministic UTF-8 JSON to stdout (or `--out <path>`).
- `--js-wrap`: wraps the exact JSON payload as `window.CAIMAN_INDEX = <JSON>;` for `file://` static site compatibility.
- `--std-root <dir>`: overrides the standard-library root (defaults to `CAIMAN_STD_ROOT` or bundled `std/`).
- **Determinism:** Output contains no wall-clock timestamp and no host paths; keyed by `source_commit` (or `"untracked"` when outside git), sorted deterministically (`modules` by `id`, `symbols` by `(module_id, line, name)`, `diagnostics` by `code`, `advise_rules` by `id`). Repeated runs on the same tree are byte-identical.

### 2.3 Compiler Data Sources Reconciled
1. **Packages & Modules (`std/**/caiman.toml`, `std/**/*.cm`):** Uses `pkg::load` and brace-depth `0` AST scanning (`prototype/src/doc.rs` + `parser.rs`) to attribute every top-level `fn`, `struct`, `enum`, `trait`, `sealed trait`, `resource type`, `unique type`, and `registry` strictly to its defining file (avoiding the package-closure duplication present in `caiman-proto doc <file.cm>` today).
2. **Effects Taxonomy (`checker.rs` + `CORE_MAP.json`):** Preserves raw `with` keywords (`Net`, `Disk`, `Clock`, `Rand`, `Suspend`, `Spawn`, `Foreign[X]`) alongside `CORE_MAP.json` `alloc: "yes" | "bounded" | "no"`, mapping both onto normalized `dx_effects` filter tags (`Pure`, `Alloc`, `File`, `Net`, `Clock`, `Foreign`, `Spawn`, `Suspend`, `Rand`).
3. **Diagnostics & Advise Catalog:** Indexes every `E####` (`docs/spec/ERROR_CODES.md`), `W1501..W1505` (`pkg.rs`), `W1601..W1605`/`W1608`/`W1609`/`H1607` (`lint_size.rs`), `W1610..W1612` (`tailcall.rs`), and the 4 `--advise` rules (`advise.rs`), each with its `R-*` rule IDs, plain web-developer explanation, failing `.cm` snippet, and fixed `.cm` snippet.
4. **Guarantees `G1`–`G8`:** Loaded from the canonical guarantee table (`docs/design/ARCHITECTURE.md` section 4).

### 2.4 Bootstrap Bridge vs Final Compiler Integration
Before the Rust `caiman index --json` subcommand lands in the compiler (queued after `B-614` + `P4`), `site/scripts/extract_index.py` acts as the bootstrap indexer: it invokes `$CAIMAN_PROTO doc` across all 31 `std/**/*.cm` files, parses top-level declarations, reads `CORE_MAP.json`, `docs/spec/ERROR_CODES.md`, `tools/layers/triggers/`, and `prototype/src/{pkg,lint_size,tailcall,advise}.rs`, and emits the exact `caiman-index/1` contract. Once `caiman index --json` ships in Rust, CI compares or replaces the bootstrap output with zero schema change.

---

## 3. CLI Subcommands: `caiman explain` and `caiman search`

Both subcommands read the compiled-in `caiman-index.json` slice in milliseconds (zero network access, zero project load required).

### 3.1 `caiman explain <CODE>`
```text
caiman explain [--json] <CODE>
```
- Accepts `E####`, `W####`, `H####`, rule IDs (`R-OWN-2`, `R-REG-1`), or `--advise` rule IDs (`manual_try`, `state_never_built`, `state_wildcard`, `type_code`), case-insensitive.
- Human output prints: code, family, severity, rule IDs, plain explanation, *"Why the checker rejects it"* failing `.cm` snippet, *"How to fix it"* fixed `.cm` snippet, and example `--diagnostics=json` shape.
- `--json` prints the exact matching object(s) from `diagnostics[]` or `advise_rules[]` in `caiman-index/1` format.
- Exit codes: `0` when found, `1` when unknown code, `2` on usage error.

### 3.2 `caiman search <QUERY>`
```text
caiman search [--json] [--effect <TAG>] [--module <MOD>] [--kind <KIND>] [--include-internal] <QUERY>
```
- Supports **Hoogle-style type signature queries** (e.g., `"Bytes -> Result"`, `"Arena"`, `"Option[Int]"`, `"Unit -> Bytes"`) and identifier/doc keyword queries.
- Filters combinable via `--effect` (`Pure`, `Alloc`, `File`, `Net`, `Clock`, `Foreign`, `Spawn`, `Suspend`, `Rand`), `--module` (`std.text`, `std.http`, ...), `--kind` (`fn`, `struct`, `enum`, `trait`, `sealed_trait`, `resource_type`, `unique_type`, `registry`), and `--include-internal` (default false, hiding `_`-prefixed helpers).
- `--json` emits `{ "query": ..., "count": N, "results": [ ... ] }` using `symbols[]` entries from `caiman-index/1`.

---

## 4. Native Rust MCP Server: `caiman mcp`

### 4.1 Transport, Packaging & Safety Guarantees
- **Command:** `caiman mcp [--root <workspace>] [--std-root <dir>]`
- **Transport:** `stdio` JSON-RPC 2.0 (newline-delimited JSON frames over stdin/stdout; all server logs go exclusively to stderr so stdout remains valid JSON-RPC).
- **Zero external runtime dependencies:** Compiled directly into the `caiman` Rust binary (`prototype/` / `crates/`); requires no Node.js, npm, Python, or external packages.
- **Safety & sandbox invariants:**
  - Never executes arbitrary shell commands or downloads network dependencies.
  - Only reads files inside the configured workspace `--root` (or explicit `file` paths validated to stay inside `--root` when `--root` is set, rejecting path traversal / symlinks outside root) or inline `source` strings passed in tool arguments.
  - `caiman_test_sim` runs strictly in the deterministic interpreter (`--seed`) with a bounded step budget (`max_steps`, default `100_000`) and simulated handlers only—never touching host network sockets or host disk outside virtual test fixtures.
  - Every response is deterministic for identical inputs.

### 4.2 MCP Capabilities (`initialize` & `resources`)
`initialize` advertises:
- `protocolVersion`: `"2024-11-05"`
- `serverInfo`: `{ "name": "caiman", "version": "<semver+git>" }`
- `capabilities`: `{ "tools": { "listChanged": false }, "resources": { "subscribe": false, "listChanged": false } }`

**MCP Resource:**
- URI: `caiman://skill/author`
  - `name`: `"Caiman Authoring Skill"`
  - `mimeType`: `"text/markdown"`
  - `description`: `"Practical guide to Caiman ownership modes, arenas, effects, Result/try, diagnostics, and core identity rules."`
  - `resources/read` returns the embedded text of `docs/design/CAIMAN_AUTHOR_SKILL.md` matching the binary's language surface.

### 4.3 Tool Specifications (6 Tools)

#### Tool 1: `caiman_check`
Runs parse, package resolution, effect checking, ownership/region/type checking, and optional `--advise` hints on a file path or inline source without executing code.
- **Input Schema:**
  ```json
  {
    "type": "object",
    "properties": {
      "path": { "type": "string", "description": "Workspace-relative path to a .cm file." },
      "source": { "type": "string", "description": "Inline .cm source code (alternative to path)." },
      "lint_deny": { "type": "boolean", "default": false, "description": "Treat size/complexity limits as deny errors." },
      "advise": { "type": "boolean", "default": false, "description": "Include --advise pattern hints." }
    },
    "oneOf": [ { "required": ["path"] }, { "required": ["source"] } ],
    "additionalProperties": false
  }
  ```
- **Output Schema (structured JSON content):**
  ```json
  {
    "type": "object",
    "required": ["ok", "schema", "diagnostics", "advise_hints"],
    "properties": {
      "ok": { "type": "boolean" },
      "schema": { "type": "integer", "const": 1 },
      "diagnostics": {
        "type": "array",
        "items": {
          "type": "object",
          "required": ["code", "severity", "phase", "span", "rule", "reason", "fix"],
          "properties": {
            "code": { "type": ["string", "null"] },
            "severity": { "type": "string", "enum": ["error", "warning"] },
            "phase": { "type": "string", "enum": ["compile", "run"] },
            "span": {
              "type": "object",
              "required": ["file", "line", "end_line"],
              "properties": {
                "file": { "type": "string" },
                "line": { "type": ["integer", "null"] },
                "end_line": { "type": ["integer", "null"] }
              }
            },
            "rule": { "type": ["string", "null"] },
            "reason": { "type": "string" },
            "fix": { "type": ["string", "null"] }
          }
        }
      },
      "advise_hints": {
        "type": "array",
        "items": {
          "type": "object",
          "required": ["rule", "line", "kind", "name", "what", "fix"],
          "properties": {
            "rule": { "type": "string" },
            "line": { "type": "integer" },
            "kind": { "type": "string" },
            "name": { "type": "string" },
            "what": { "type": "string" },
            "fix": { "type": "string" }
          }
        }
      }
    }
  }
  ```

#### Tool 2: `caiman_explain_error`
Looks up an error, warning, hint, `R-*` rule, or `--advise` rule from the embedded `caiman-index/1` catalog.
- **Input Schema:**
  ```json
  {
    "type": "object",
    "required": ["code"],
    "properties": {
      "code": { "type": "string", "description": "Error/warning/hint code (e.g. E0102, W1610, H1607), rule ID (R-OWN-2), or advise rule (manual_try)." }
    },
    "additionalProperties": false
  }
  ```
- **Output Schema:**
  ```json
  {
    "type": "object",
    "required": ["found", "matches"],
    "properties": {
      "found": { "type": "boolean" },
      "matches": {
        "type": "array",
        "items": {
          "type": "object",
          "required": ["code", "kind", "severity", "family", "rules", "title", "plain_explanation", "failing_snippet", "fixed_snippet"]
        }
      }
    }
  }
  ```

#### Tool 3: `caiman_search_std`
Searches the 31 `std/` modules by Hoogle-style type signature, symbol name, doc text, effect tags, and layer.
- **Input Schema:**
  ```json
  {
    "type": "object",
    "required": ["query"],
    "properties": {
      "query": { "type": "string", "description": "Hoogle signature (e.g. 'Bytes -> Result'), type name ('Arena'), or keyword." },
      "effects": {
        "type": "array",
        "items": { "type": "string", "enum": ["Pure", "Alloc", "File", "Net", "Clock", "Foreign", "Spawn", "Suspend", "Rand"] }
      },
      "module": { "type": "string", "description": "Optional module id filter, e.g. 'std.text'." },
      "kind": { "type": "string", "enum": ["fn", "struct", "enum", "trait", "sealed_trait", "resource_type", "unique_type", "registry"] },
      "layer": { "type": "integer", "enum": [1, 2] },
      "include_internal": { "type": "boolean", "default": false },
      "limit": { "type": "integer", "minimum": 1, "maximum": 50, "default": 15 }
    },
    "additionalProperties": false
  }
  ```
- **Output Schema:**
  ```json
  {
    "type": "object",
    "required": ["query", "total_matches", "results"],
    "properties": {
      "query": { "type": "string" },
      "total_matches": { "type": "integer" },
      "results": {
        "type": "array",
        "items": {
          "type": "object",
          "required": ["id", "name", "kind", "module_id", "layer", "signature", "dx_effects", "raw_effects", "doc", "core", "examples"]
        }
      }
    }
  }
  ```

#### Tool 4: `caiman_type_at`
Inspects the inferred/declared type, ownership mode, region (`@a`), and effects of the expression or binding at `(file, line, column)`.
- **Implementation Note:** Current `prototype/src/lexer.rs` tracks `line` only (not column). `caiman_type_at` requires span `(line, col)` metadata on tokens/AST nodes (introduced with `COMPILER_ARCH` A1 spans or a targeted span pass) and returns line-scoped candidates if column disambiguation is ambiguous.
- **Input Schema:**
  ```json
  {
    "type": "object",
    "required": ["path", "line"],
    "properties": {
      "path": { "type": "string", "description": "Workspace-relative path to a .cm file." },
      "line": { "type": "integer", "minimum": 1 },
      "column": { "type": "integer", "minimum": 1, "description": "Optional 1-based UTF-8 column." },
      "source": { "type": "string", "description": "Optional unsaved buffer override for path." }
    },
    "additionalProperties": false
  }
  ```
- **Output Schema:**
  ```json
  {
    "type": "object",
    "required": ["found", "function", "items"],
    "properties": {
      "found": { "type": "boolean" },
      "function": {
        "type": ["object", "null"],
        "properties": {
          "name": { "type": "string" },
          "declared_effects": { "type": "array", "items": { "type": "string" } },
          "inferred_effects": { "type": "array", "items": { "type": "string" } }
        }
      },
      "items": {
        "type": "array",
        "items": {
          "type": "object",
          "required": ["name", "kind", "type", "mode", "region", "effects"],
          "properties": {
            "name": { "type": "string" },
            "kind": { "type": "string", "enum": ["param", "binding", "expr", "call", "fn"] },
            "type": { "type": "string" },
            "mode": { "type": ["string", "null"], "enum": ["borrow", "var", "own", "unique", null] },
            "region": { "type": ["string", "null"] },
            "effects": { "type": "array", "items": { "type": "string" } }
          }
        }
      }
    }
  }
  ```

#### Tool 5: `caiman_test_sim`
Runs deterministic simulation (or `test` blocks under a seed) in the in-process interpreter with fault injection, returning the trace, FNV-1a 64 `trace_hash`, and any runtime diagnostics.
- **Input Schema:**
  ```json
  {
    "type": "object",
    "properties": {
      "path": { "type": "string" },
      "source": { "type": "string" },
      "seed": { "type": "integer", "minimum": 0, "default": 1 },
      "loss": { "type": "number", "minimum": 0.0, "maximum": 1.0, "default": 0.0 },
      "max_delay": { "type": "integer", "minimum": 0, "default": 0 },
      "max_skew": { "type": "integer", "minimum": 0, "default": 0 },
      "torn": { "type": "boolean", "default": false },
      "max_steps": { "type": "integer", "minimum": 1, "maximum": 1000000, "default": 100000 },
      "args": { "type": "array", "items": { "type": "string" }, "default": [] }
    },
    "oneOf": [ { "required": ["path"] }, { "required": ["source"] } ],
    "additionalProperties": false
  }
  ```
- **Output Schema:**
  ```json
  {
    "type": "object",
    "required": ["ok", "seed", "trace_hash", "exit_status", "ops", "stdout", "trace", "failures", "diagnostics"],
    "properties": {
      "ok": { "type": "boolean" },
      "seed": { "type": "integer" },
      "trace_hash": { "type": "string", "pattern": "^[0-9a-f]{16}$" },
      "exit_status": { "type": ["integer", "null"] },
      "ops": { "type": "integer" },
      "stdout": { "type": "array", "items": { "type": "string" } },
      "trace": { "type": "array", "items": { "type": "string" } },
      "failures": { "type": "array", "items": { "type": "string" } },
      "diagnostics": { "type": "array", "items": { "type": "object" } }
    }
  }
  ```

#### Tool 6: `caiman_audit_diff` (and CLI `caiman --audit --diff`)
Computes the semantic compliance diff between two program revisions (`base` and `head`, either file paths or git-ref/source pairs) using `caiman-audit/1` rows (`prototype/src/audit.rs`): added/removed effects per function, new `Disk`/`Net`/`Clock`/`Rand`/`Foreign` call sites, new `@foreign` declarations, changed `discard` sites, new `reveal`/`compare` calls, dropping audit channels, and unresolved dynamic calls.
- **CLI companion:** `caiman --audit --diff [--json] <base.cm> <head.cm>` (and `caiman-proto --audit --diff ...`).
- **Input Schema:**
  ```json
  {
    "type": "object",
    "required": ["base_path", "head_path"],
    "properties": {
      "base_path": { "type": "string", "description": "Path to baseline .cm file." },
      "head_path": { "type": "string", "description": "Path to modified .cm file." },
      "include_std_fns": { "type": "boolean", "default": false },
      "check_peers_file": { "type": "string", "description": "Optional host:port allowlist file." }
    },
    "additionalProperties": false
  }
  ```
- **Output Schema:**
  ```json
  {
    "type": "object",
    "required": ["schema", "summary_delta", "added", "removed", "unchanged_count", "peer_check_failed"],
    "properties": {
      "schema": { "type": "string", "const": "caiman-audit-diff/1" },
      "summary_delta": {
        "type": "object",
        "additionalProperties": { "type": "integer" }
      },
      "added": { "type": "array", "items": { "type": "object" } },
      "removed": { "type": "array", "items": { "type": "object" } },
      "unchanged_count": { "type": "integer" },
      "peer_check_failed": { "type": "boolean" }
    }
  }
  ```

---

## 5. Static Site & CI Freshness Integration

- The static site (`site/`) consumes `caiman-index.js` (generated from `caiman-index.json`) so every symbol, effect badge, `CORE_MAP.json` contract, and `E####`/`W####`/`H####` card is derived from compiler truth and works over `file://` with zero external CDNs or network requests.
- Once `caiman index --json` ships in the Rust binary, a CI check (`caiman index --json --check site/data/caiman-index.json`) verifies that committed site data matches the compiler output byte-for-byte. Until then, `site/scripts/test_extract_index.py` validates extraction determinism and schema conformance against `origin/main`.

---

## 6. Draft Decision Entry for `DECISIONS.md` (Proposed — Not Yet Decided)

> **Note:** Per `AGENTS.md`, proposed entries are not binding until the owner confirms and records them in `DECISIONS.md`.

```markdown
**119.X DX-0.1 self-documented toolchain (`caiman index --json`, native `caiman mcp`, `caiman explain`/`search`, `--audit --diff`, and static site) sequenced after B-614 and P4, before tag `v0.1.0` (proposed, pending owner confirmation; amends `docs/plans/PRIORITIES.md` P3/Not now website/docs-site rows)**

Question: Should Caiman adopt a compiler-derived single-source-of-truth index (`caiman-index/1`), an embedded `stdio` JSON-RPC 2.0 `caiman mcp` server in the Rust `caiman` binary, `caiman explain`/`search` CLI commands, `--audit --diff`, and a zero-dependency static site (`site/`), and where should that `DX-0.1` cut sit in `docs/plans/PRIORITIES.md`?

Alternatives:
1. Build `DX-0.1` in five size-M compiler/CI tasks (indexer + explain/search, core `caiman mcp`, `type_at` + `test_sim`, `--audit --diff`, CI freshness + static site build) sequenced **after `B-614` (parameter-mode default flip, `DECISIONS.md` 118.71) and Item `P4` (`x86_64-linux` native runner) and before `E10` / tag `v0.1.0`**, while maintaining a bootstrap Python extractor (`site/scripts/extract_index.py`) and offline static `site/` in the interim with honest prototype/platform-limit notices (chosen).
2. Build `caiman mcp` as an external Node.js or Python package wrapping `caiman-proto` (rejected: introduces external runtime dependencies and duplicates parser/type/effect logic outside the Rust compiler, risking drift with `checker.rs` and `types.rs`).
3. Ship `DX-0.1` before `B-614` (rejected: `B-614` flips parameter-mode syntax across `std/` and examples; indexing and authoring-skill snapshots stabilize once `B-614` lands).
4. Defer all docs site and MCP work until after `v0.1.0` (rejected: early evaluators and AI coding agents need accurate `caiman-proto` / `caiman` error explanations, signature/effect discovery, and MCP tools for the `v0.1.0` preview).

Choice: Alternative 1 (`DX-0.1` cut after `B-614` + `P4`, before `E10` / `v0.1.0`). Keep the `site/` bootstrap extractor and static pages honest about prototype status and missing `x86_64-linux` evidence until `P4` passes; obey `DECISIONS.md` 62.3 claims discipline (state measured intervals only; no unverified speed comparisons against Rust).

Reasoning: Embedding `caiman-index/1` and `caiman mcp` directly in the Rust binary guarantees zero runtime dependency install, deterministic outputs matching `checker.rs`/`types.rs`/`audit.rs`, and strict Apache-2.0 cleanliness. Placing the cut after `B-614` avoids churn in every indexed signature and authoring example, and placing it after `P4` ensures public site claims match verified three-platform Tier 1 evidence before `v0.1.0` is tagged.

Reversal triggers:
- If `caiman index --json` or `caiman mcp` increases `prototype/` release build time or binary size beyond 15% of baseline, split `caiman-mcp` into a workspace crate sharing the compiler library (`COMPILER_ARCH` A1) instead of compiling into `caiman-proto`.
- If `B-614` slips past `P4`, decouple the `caiman mcp` / `caiman index --json` structural work from `B-614` and emit a `mode_surface` version field (`"legacy"` vs `"read_default"`) in `caiman-index/1`.
- If `site/scripts/extract_index.py` diverges from `caiman-proto` on any `std/**/*.cm` module or diagnostic code, halt site updates until the Rust `caiman index --json` command replaces it.

What changes in other documents: `docs/design/SELF_DOCUMENTED_DX_AND_MCP_SPEC.md`, `docs/spec/CAIMAN_INDEX_SCHEMA.md`, `docs/design/CAIMAN_AUTHOR_SKILL.md`, `docs/plans/PRIORITIES.md`, `DOCS_MAP.md`.
```
