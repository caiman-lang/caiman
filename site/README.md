# Caiman Self-Documented Static Site

Status: draft
Area: tooling-devex
Covers: site/

Static, offline-first developer documentation and explorer surfaces backed directly by compiler-derived metadata (`site/data/caiman-index.json` and `site/data/caiman-index.js`) conforming to `docs/spec/CAIMAN_INDEX_SCHEMA.md`.

## Zero-Server `file://` Usage

Every HTML page under `site/` loads `data/caiman-index.js` via a standard `<script src="data/caiman-index.js"></script>` tag rather than relying on `fetch()`. Open any page directly in a browser over `file://` without starting an HTTP server or hitting CORS restrictions:

- `site/index.html` — Technical overview, current prototype limits first, grounded syntax/trace demonstrations, guarantees `G1`–`G8`, and live index telemetry.
- `site/stdlib.html` — Hoogle-style type signature and effect explorer over all 35 `std/` modules.
- `site/errors.html` — Diagnostic explorer (`E####`, `W####`, `H####`, `--advise` rules) with side-by-side failing vs fixed `.cm` snippets, linked recipes, and 1-click AI Fix Context copy.
- `site/recipes.html` — Verified Wrong-vs-Fix recipes tour (`001`–`021`) with compiler/`--seed 1` error messages, unified diffs, safety rationales, and cross-links to `errors.html`.
- `site/agents.html` — Agent & Editor Hub with `caiman mcp` JSON configurations (Claude Code, Antigravity, Cursor, Zed), `--diagnostics=json` / `--audit` / `--seed` verification workflow, and the authoring skill from `docs/design/CAIMAN_AUTHOR_SKILL.md`.

## Regenerating the Index

Until the planned `DX-0.1` Rust subcommand `caiman index --json` lands (`docs/design/SELF_DOCUMENTED_DX_AND_MCP_SPEC.md`), `site/scripts/extract_index.py` extracts the live catalog from `docs/spec/ERROR_CODES.md`, `CORE_MAP.json`, `std/**/*.cm`, `tools/layers/triggers/`, `docs/recipes/`, `prototype/src/`, and `$CAIMAN_PROTO doc`:

```sh
CAIMAN_STD_ROOT=std CAIMAN_PROTO=prototype/target/release/caiman-proto \
  python3 site/scripts/extract_index.py
```

Run the extractor verification suite (Python 3 standard library `unittest` only; use `discover -s site/scripts` or invoke the script directly so `site/` does not collide with Python's stdlib `site` module):

```sh
python3 -m unittest discover -s site/scripts -p "test_*.py" -v
python3 site/scripts/test_extract_index.py
```

Repeated runs on the same commit are deterministic and byte-identical (keyed by `source_commit`, with no wall-clock timestamps and no host-specific absolute paths).

## Policy & License

- **100% Apache-2.0 (DRAFT) self-authored:** All HTML, CSS, vanilla JS, and Python scripts under `site/` are authored in-repository with zero external CDNs, zero Google Fonts, zero npm/Node packages, and zero analytics or tracking scripts.
- **Claims discipline (`DECISIONS 62.3`):** Site copy keeps prototype and Tier 1 platform limits upfront and distinguishes what `caiman-proto` implements today from planned `DX-0.1` capabilities.
