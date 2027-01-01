# Caiman Language Server (`caiman lsp`), Auditor Lenses, and Editor Integration

Status: current
Area: tooling
Covers: prototype/src/lsp.rs, prototype/src/ide_complete.rs, editors/vscode/

This specification defines the Caiman Language Server Protocol (LSP 3.17) server compiled directly into the `caiman` binary (`caiman lsp --stdio`), its auditor X-Ray lenses (`prototype/src/lsp_audit.rs`), its type-directed completion engine (`prototype/src/ide_complete.rs`), and the zero-telemetry editor bundle (`editors/vscode/`).

## 1. Protocol & Architecture

- **Transport:** LSP 3.17 JSON-RPC 2.0 over `stdin`/`stdout` with `Content-Length` framing (`16 MiB` frame cap). Zero external runtime dependencies (no Node.js, Python, or JVM server process) and zero outbound sockets.
- **Workspace Sandboxing:** Every `file://` URI is percent-decoded, canonicalized, and verified to stay inside the `--root` workspace directory (`-32602` on path traversal).
- **Strict PII Guard:** Values of `Classified[T]` bindings and `personal: true` error payloads are never echoed in hover tooltips, inlay hints, diagnostics, or logs.
- **Incremental Package Cache (`IdePackageCache`):** Dependency package files and manifests are indexed by SHA-256 (`prototype/src/sha256.rs`). Keystrokes in the active buffer re-parse only the edited file via `ide_ast::parse_for_ide`, leaving sibling packages cached in memory.
- **In-Memory Unsaved Buffers:** `textDocument/didChange` updates an in-memory `World` and `Loaded` representation without writing temporary files to disk, preserving exact `audit.rs` and `allocs.rs` parity during live editing.

## 2. Capabilities & Code Actions

`caiman lsp` implements:

- `textDocument/publishDiagnostics` with UTF-8/UTF-16 column spans and type-directed `help:` suggestions (`E1407`, `E0506`, `E0706`, `E1401`, `E1402`, `E0107`).
- `textDocument/completion` (`ide_complete::complete_at`) with sequential missing `enum` variant ranking, linear resource action prioritization, opaque-safe field filtering (`E0706`), and UFCS package operation discovery.
- `textDocument/hover` showing inferred types, modes, effect rows, `Classified` PII warnings, doc comments (`///` and `// core:`), and `examples` counts.
- `textDocument/signatureHelp` with active parameter tracking.
- `textDocument/definition`, `textDocument/typeDefinition`, and `textDocument/implementation` (`dyn Trait` to concrete `impl Trait for Adapter`).
- `textDocument/references`, package-safe `textDocument/rename` (`prepareRename` + `rename`), and deterministic `textDocument/formatting`.
- `textDocument/codeAction` quick-fixes:
  - `Fill remaining match arms`
  - `Fill missing struct fields`
  - `Add missing with <Effects>` (`E0301`)
  - `Wrap in with resource scope` (`E0107`)
  - `Promote let -> var` (`E0118`, `E0112`, `E0113`)

## 3. Author & Auditor Profiles (`lsp_audit.rs`)

Two profiles control inlay hint density (`caiman.auditorMode`, toggled via `Alt+Shift+A` or `caiman/setAuditorMode`):

- **Author mode (default):** Displays concise `Classified[T]` / `personal: true` PII badges, audited reveal markers, and `allocs.rs` heap-allocation / `0-alloc loop` hints.
- **Auditor mode (`Alt+Shift+A`):** Additionally surfaces inferred `let` types, call-site and function `with <Effects>` / `@pure` badges, and `@foreign` / `ctx_detach` trust boundary markers.

`textDocument/semanticTokens/full` encodes four dedicated modifiers (`caiman.classifiedPii`, `caiman.linearResource`, `caiman.mutableVar`, `caiman.trustBoundary`), and `textDocument/codeLens` renders live `--audit` summary banners (`caiman.showAuditSummary`) above `main`, `@export`, `@foreign`, and `ctx_detach`, alongside runnable `test` (`caiman.runTestSeeded`) and `bench` (`caiman.runBench`) lenses.

## 4. Performance & Parity Ratchets

| Ratchet | Scope | Threshold |
|---|---|---|
| `P-LSP-0` | Batch front-end instruction overhead (`--time-front`) | `<= +1.0%` (`+0.0%` via isolated `ide_ast.rs`) |
| `P-LSP-1` | `completion`, `hover`, `signatureHelp` on 50-pkg 100k-LOC workspace | `p95 <= 15 ms`, `p99 <= 30 ms` |
| `P-LSP-2` | Auditor CodeLens & allocation hint parity vs `--audit` and `--emit-allocs` | `100%` equality (`0` false negatives) |

## 5. Editor Setup

### VS Code, Cursor, Antigravity, Windsurf, and VSCodium (`editors/vscode/`)

`editors/vscode/` is a zero-dependency, zero-telemetry extension (`package.json`, `syntaxes/caiman.tmLanguage.json`, `src/extension.ts`, `out/extension.js`). Point `caiman.lsp.path` to the `caiman` binary (or `caiman-proto`).

### Neovim (`nvim-lspconfig`)

```lua
local lspconfig = require('lspconfig')
local configs = require('lspconfig.configs')

if not configs.caiman then
  configs.caiman = {
    default_config = {
      cmd = { 'caiman', 'lsp', '--stdio' },
      filetypes = { 'caiman' },
      root_dir = lspconfig.util.root_pattern('caiman.toml', '.git'),
      settings = { caiman = { auditorMode = false } },
    },
  }
end
lspconfig.caiman.setup({})
```

### Zed (`settings.json`)

```json
{
  "lsp": {
    "caiman": {
      "binary": {
        "path": "caiman",
        "arguments": ["lsp", "--stdio"]
      }
    }
  }
}
```
