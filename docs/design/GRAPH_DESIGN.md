# GRAPH_DESIGN: a code-and-performance graph for Caiman (adversarial design pass)

Status: current
Area: design
Covers: tools/graph.py, tools/test_graph.py, CORE_MAP.json, docs/spec/ALLOC_REPORT_SPEC.md

**Status:** adopted as a join layer (DECISIONS 103.9); v1 built by lane 023 (`tools/graph.py`, `tools/test_graph.py`, usage in the tool's docstring; deviations in lanes/done/023-HANDOFF.md). The site-id change of section 2 is implemented (docs/spec/ALLOC_REPORT_SPEC.md section 1). **Date:** 2026-10-12. **Author:** Fable design pass (owner permits Fable for design, 40.5). **Builds on:** DECISIONS 103.2, 103.3, 103.6, 103.8, 47.1, 48.3; docs/spec/CORE_MAP_SPEC.md; docs/spec/ALLOC_REPORT_SPEC.md; docs/spec/PACKAGES.md; lane 017 (unmerged). Estimates and anything marked *speculative* are unverified.

## 0. The interpretation, challenged

The brief reads "an optimal graph" as a project knowledge graph: pieces, tests, benchmarks, decisions, joined so tools and people can find what to tune. There is a second reading: the compiler's own program graph (HIR facts, MIR call graph) that makes the generated code optimal. Lane 017 already builds that one. This file takes the first reading but with one rule that keeps the two from diverging: **every edge about code (`calls`, `allocates_at`, `in_package`) is emitted by the compiler, never re-derived by an external scanner.** If the owner meant the second reading, the answer is docs/design/COMPILER_ARCH.md plus lane 017, and this file should be dropped.

The second challenge is to the word "unified". The repo already has four generated views (CORE_MAP.json, docs/generated/MATRIX.md, `--emit-allocs`, `--emit-contexts`) and they are already out of step: docs/generated/MATRIX.md shows 66 core pieces while CORE_MAP.json has 242 std pieces. A fifth hand-shaped artifact would be a fifth staleness surface. So the design is not a new graph file people maintain; it is **a join layer over producers that already exist, with one id scheme and one query tool**, and nothing derived is committed.

## 1. Questions the graph must answer, ranked by value

1. **What to tune next** (103.3): pieces that a measured workload reaches, ordered by measured self instructions, that allocate, and have no baseline or no tuning note. Today this needs docs/measurements/PROFILE_B5a.md, CORE_MAP.json, `--emit-allocs` and a head. Value: this is the stated purpose of the core map.
2. **What changed between two builds, per piece and per site** (103.6, 103.8): instructions per function (callgrind rows) and allocations per site (alloc report diff) joined to piece ids, with provenance.
3. **Blast radius**: if I change piece X, which workloads, tests, packages and sites are affected (reverse of `reaches` and `calls`).
4. **Coverage holes per 47.1**: pieces reached only by the broker (L4) with no unit or differential test; rules with empty matrix cells. docs/generated/MATRIX.md answers the second half today.
5. **Claim checks**: `alloc=no` against static sites and run-time counts (ALLOC_REPORT_SPEC 6 does this); `hot=` against measured reaches (nothing does this; 378 of 394 pieces say `hot=none` and the 16 that do not were filled by a tool from callgrind JSON that is not in the repo).
6. **History**: which decisions, lanes and predictions mention a piece or rule.
7. **Package aggregates** (103.5 item 4): instructions and bytes per package per request.

Ten concrete queries (CLI syntax of section 4):

1. `graph q tune --workload cg-produce --alloc --no-baseline` : pieces on the Produce hot path that allocate and have no baseline, ordered by self instructions.
2. `graph q diff --from B5a --to B5b --kind site` : allocation count and bytes per site between two builds, divided by requests.
3. `graph q diff --from B4 --to B5a --kind piece` : self instructions per piece between builds, with new and gone rows.
4. `graph q tests std.data.vi_push` : tests by kind that cover a piece, each edge labelled `name` or `measured`.
5. `graph q decisions runtime.rt_bytes.rt_bytes_push_be` : decisions and lanes whose text names the piece.
6. `graph q reach --reverse std.data.vi_push` : workloads and callers that reach a piece, with instructions per request per workload.
7. `graph q holes --only-reached-by broker` : pieces with measured reaches from the broker and no unit or diff test (the 47.1 hole).
8. `graph q claims --field alloc` : pieces whose `alloc=` claim disagrees with sites or with a run-time report.
9. `graph q package broker --workload cg-produce` : per package, pieces reached, self instructions, sites, bytes per request.
10. `graph q predictions R-SLC-1` : predictions whose text names the rule, with outcome.

Queries 1 to 3 carry most of the value. If they are not run in the first three tuning lanes, section 5 applies.

## 2. Data model

### Node types

| type | id | source | hand-written part |
|---|---|---|---|
| piece | `std.data.vi_push`, `runtime.rt_bytes.rt_bytes_new` (103.2 ids, unchanged) | CORE_MAP.json | `cost`, `alloc`, `syscalls`, `tune` |
| rule | `R-BYT-10` | rule_tests.rs, mutation_tests.rs (via core_map.py matrix) | none |
| site | see id scheme below | `--emit-allocs --json` | none |
| package | `std`, `broker`, `main` | `--emit-contexts --json` (new flag, same data as the DOT) | the manifest, which exists anyway |
| test | `std16_data_01`, `rt_pool`, `diff_corpus` | test file names (core_map.py already resolves them) | none |
| workload | `cg-produce`, `cg-fetch`, `k1`..`k4` | bench scripts | the list |
| build | `B5a`, or any commit; carries provenance per 73.1 | profile and report files | none |
| decision | `103.6` | DECISIONS.md | the decision text, which exists anyway |
| lane | `019` | lanes/queue, lanes/done | none |
| prediction | `PS-P1a` | bench/primitives/predictions.json | exists anyway |

### Edge types, each with a provenance tag

| edge | from -> to | provenance | source |
|---|---|---|---|
| `calls` | piece -> piece | `compiler` | today `functions[].calls` of `--emit-allocs`; after lane 017 merges, the MIR `Call{callee}` terminators (same ids, one dump) |
| `reaches` | workload -> piece, with `build`, `self_instr`, `inclusive_instr`, `calls_count` | `measured` | callgrind_run.py, extended to keep `cfn=`/`calls=` records (today it drops them and keeps self cost only) |
| `allocates_at` | piece -> site, with `kind`, `effects`, `hot` | `compiler` | `--emit-allocs` |
| `site_count` | build -> site, with `count`, `bytes`, `zeroed`, `copied`, `live` | `measured` | `caiman-alloc-report/1` (lane 020) |
| `in_package`, `depends` | piece -> package, package -> package (`declared`, `used`) | `compiler` | `--emit-contexts --json` |
| `tested_by` | piece or rule -> test, with `kind` | `name` (`measured` once gcov or Rust coverage lands, 48.3) | core_map.py matrix |
| `baseline` | piece -> build, with `instr`, `per` | `measured` | core_baselines.json |
| `mentions` | decision, lane or prediction -> piece or rule | `name` | grep for ids in DECISIONS.md, lanes/, predictions.json |

`hot` on a piece stops being a hand field: it is the set of workloads with a `reaches` edge. `tests=` stops being hand-written for std pieces: core_map.py already finds the tests that call a function (`unlisted_tests` counts them); it writes that list instead of checking a claimed one. That leaves four hand fields per piece (`cost`, `alloc`, `syscalls`, `tune`), two of which are checked against measurement.

### Stable ids

- **Pieces** keep `layer.area.fn`. A rename or a file move changes the id. Rule: the lane that renames or moves a public piece appends one line to `tools/graph_renames.tsv` (`old_id<TAB>new_id<TAB>commit`); the query tool applies the map when joining older builds, baselines and reports. *Speculative:* core_map.py could store a normalised body hash per piece and propose rename lines when a hash reappears under a new id; worth doing only when the rename file grows past a few dozen lines.
- **Sites**: ALLOC_REPORT_SPEC hashes `file:line:ordinal:kind`. Any line inserted above a site in the same file changes its id; std and runtime gained 8,667 lines in two days, so cross-build site diffs would mostly show "new" and "gone". Proposal to change before lane 020 freezes the wire form: hash `piece_id:kind:ordinal_in_function` instead. The id then survives edits elsewhere in the file and moves of the function, and changes only when a site of the same kind is added above it in the same function. The 64-bit FNV form, the `CAIMAN_SITE_<kind>_<n>` constants and the collision check stay as specified. Non-core functions (broker, kernels) use `package.fn` as the piece id.
- **Rules, decisions, lanes, predictions, tests** already have stable ids by convention; nothing changes.
- **Builds** are named by label plus commit, as BUILD_PROGRESS.md does today; a profile file without provenance is rejected (73.1).

### What is generated, what is hand-written, where it lives

- Hand-written: the four `// core:` fields, manifests, decision text, lane text, the renames file, the workload list. Nothing else.
- Generated and committed: CORE_MAP.json (as today), `bench/profiles/<build>/<workload>.callgrind.json` (small, one per build and workload; today these numbers live only in PROFILE_*.md prose), `bench/sites/<build>/<program>.sites.json`, alloc reports per build.
- Generated and **not** committed: `graph.json` (the join, rebuilt in seconds) and every query output. The gate checks that committed inputs are not stale (the existing CORE_MAP rule) and nothing about the join.
- Form: plain JSON files plus `tools/graph.py`, no database. Size estimate: under 5,000 nodes and 50,000 edges for years; a Python dict answers every query above in under a second. A database adds a dependency, a migration surface and a second place to be stale, for no query the CLI cannot do. If ad hoc multi-hop questions appear, `graph.py export --sqlite` is the step, not a graph database.

## 3. Six objections, answered or conceded

**1. One graph versus several views.** Objection: the four existing views already disagree; a join layer inherits every inconsistency and hides it behind one answer. Answer: the join refuses to answer when inputs disagree on a build (different commits in provenance) and prints the gap. Concession: the graph adds no facts; its whole value is removing the manual join. If the manual join is rare, the graph is not worth a lane (section 5).

**2. Static call graph versus dynamic profile edges.** Objection: the static graph (`functions[].calls`, later MIR) is complete but says nothing about heat; callgrind edges are true for one workload, one build, one input size, and miss anything that did not run. Mixing them produces a `hot` that is either stale or over-broad. Answer: they are different edge types and never merge: `calls` (compiler) answers blast radius; `reaches` (measured, with build and workload) answers what to tune. `hot` is derived from `reaches` only, and a `reaches` edge expires when its build is older than the piece's last change (the diff is still possible, the hot tag is not). Concession: the kernels K1 to K4 are not profiled with callgrind today, so until they are, "hot" means "hot in the broker".

**3. Graph database versus generated JSON plus a query CLI.** Objection: a real graph store gives ad hoc traversal, and lanes will want questions nobody listed. Answer: the agents that will use this (Haiku builders, Sonnet validators) call a CLI far more reliably than they write Cypher, and every question in section 1 is one or two hops. Conceded: named queries are a closed set; the SQLite export is the escape hatch and costs one function.

**4. Compiler-owned versus external scan.** Objection: pkg.rs finds references on tokens (docs/spec/PACKAGES.md: "a local variable called like a foreign function is a false positive"), core_map.py matches test ids by regex, and `mentions` is grep; a graph built on these carries wrong edges, and 48.3 set a reversal trigger at 10 percent disagreement. Answer: provenance is part of each edge, name-based edges never gate anything, and code edges move to the compiler as it grows them (MIR gives `calls`; a real resolver replaces token matching). The external part shrinks to decisions, lanes, tests and predictions, which have no compiler to own them. Conceded: until MIR merges, `calls` comes from allocs.rs, whose call graph was built for another purpose and not validated as complete.

**5. Id stability.** Objection: `layer.area.fn` breaks on every rename and file move; the renames file is hand-maintained and will be forgotten; site ids as specified break on every line shift. Answer: renames of public std pieces are rare and already visible (the gate fails on a missing baseline entry, so the lane notices); the renames file is the smallest mechanism that works, and the body-hash proposal is held in reserve. The site id change is the one concrete spec correction in this file and should be decided before lane 020 writes the constants. Conceded: no scheme survives splitting one function into two; those edges are simply new.

**6. Staleness, annotation cost, and Goodhart.** Objection: merge train 1 satisfied the "every piece has a baseline" gate by writing 328 `none` entries in one merge-time fix; the gate was met and no information was produced. A metadata graph invites more of the same: `tune=none` everywhere, `hot=` never updated, matrix cells filled by file names. Answer, in three parts. (a) Fewer hand fields: `hot` and `tests` become derived (above), so the two fields most likely to rot disappear. (b) Gates only on generated facts (parse, staleness of committed inputs, id uniqueness); never on the presence of hand-written claims beyond the id line. Holes are reported as counts per area in the query output and tracked as a trend, never driven to zero by rule. (c) Baselines come from `reaches` rows: a piece reached by a profiled workload gets its baseline from the profile automatically, with build and date; `none` is then true information (no workload reaches it) rather than a form filled in. Conceded: `cost` and `tune` stay hand-written and will drift; the only defence is that they are two fields, visible per piece in query 4, and never gated.

A seventh, smaller one: the 47.1 traceability matrix was decided on 2026-10-11 and never reached main; the flatter 103.2 core map did. This design keeps the shape that shipped: one tool, one join, zero new gates.

## 4. Minimal first version (one lane) and later extensions

**Lane: graph join v1.** Deliverables, in order:

1. `callgrind_run.py` keeps call records (`cfn=`, `calls=`, inclusive cost) and writes `bench/profiles/<build>/<workload>.callgrind.json`; the existing B5a and B5b runs are re-run locally to seed two builds (loaded laptop, instructions only, per 103.3).
2. `--emit-contexts --json` in pkg.rs (the DOT data as JSON, about 30 lines).
3. `tools/graph.py build` reads CORE_MAP.json, the sites JSON of broker and kernels, the contexts JSON, the profile JSONs, core_baselines.json, DECISIONS.md, lanes/, predictions.json, and `tools/graph_renames.tsv` (empty), and writes `graph.json` (untracked). `tools/graph.py q` implements queries 1 to 6 of section 1, text and `--json`.
4. `tools/test_graph.py`: fixtures with a synthetic rename, a synthetic +20 percent site, and a disagreeing provenance pair.

Blocking checks (five):

- C1 `graph.py build` from committed inputs is deterministic (byte-identical on two runs) and finishes in under 10 s on the laptop.
- C2 `q tune --workload cg-produce` ranks by measured self instructions; its top ten functions equal the top ten of PROFILE_B5a section 2 for the functions that have piece ids, and every row shows allocates-at sites and baseline presence.
- C3 `q diff` across the two seeded builds reports per-piece instruction deltas and per-site count deltas with provenance on both sides, and flags the synthetic +20 percent fixture.
- C4 `q piece` on `std.data.vi_push` and `runtime.rt_bytes.rt_bytes_push_be` returns tests, sites, package, reaches, decisions and lanes, each edge with a provenance tag; the rename fixture resolves.
- C5 no new hand annotation is required anywhere, no new gate rule is added, and `tools/gate.sh` passes unchanged.

Notes, not blocking: query 7 to 10; an `--md` view for people; timing.

**Later extensions, in order:** (1) `hot` and `tests` derived, hand fields removed from the spec (a spec change to docs/spec/CORE_MAP_SPEC.md, one lane with lane 015's owner); (2) baselines filled from `reaches` rows per 103.3; (3) site id scheme changed to function scope, coordinated with lane 020 before its constants land; (4) `calls` from the MIR dump once lane 017 merges, allocs.rs call graph retired; (5) `site_count` edges from lane 020 reports, and query 8's run-time half; (6) package aggregates (query 9, 103.5 item 4); (7) kernels K1 to K4 under callgrind so `hot` covers the ETL side; (8) `mentions` edges from predictions, and a check that a tuning lane's prediction names the piece it tunes; (9) body-hash rename proposals; (10) SQLite export, only on demand.

## 5. When to abandon the graph and use CORE_MAP plus grep

Any one of these, checked at the end of the third tuning lane after v1 merges:

- Query 1's ranking never differed in its top five from reading the callgrind self-cost table in the current PROFILE file. Then the join adds nothing over the profile plus `grep -n "id=" std/ runtime/`.
- No lane ran `graph.py q` as part of its work (lane logs are the evidence). A tool nobody calls is a staleness surface.
- The graph needed a fix in more than one of the three lanes (schema change, rename file, input format drift). This is the 47.1 reversal trigger, measured.
- The compiler grows a facts dump (`--emit-facts`, from lane 017's HIR facts) that answers queries 1, 3 and 8 directly; then the external join is a thin wrapper and should be folded into the compiler or dropped.
- Name-based edges disagree with measured ones on more than 10 percent of spot checks (48.3) and nobody funds the measured replacement; a graph that is known to be wrong is worse than grep, which claims nothing.

What survives abandonment: the callgrind call records, the contexts JSON and the function-scoped site ids serve the alloc report and the PRD 7 profiler on their own.
