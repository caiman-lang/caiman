# Visibility, import and aggregates: one visibility system, `import` instead of `include`, aggregate rules

Status: draft
Area: design
Covers: prototype/src/pkg.rs, prototype/src/main.rs, docs/spec/PACKAGES.md, docs/spec/CORE_CALCULUS.md, GRAMMAR.ebnf, std/caiman.toml

Date 2026-10-21. Lane 157 (design only, no code). Decision: DECISIONS 116.157. Backlog: B-448 (import), B-229 (one visibility system), B-226 (aggregates) decided here; B-450 placed in lane 158; B-096 and B-552 partly covered (section 9). Everything marked *verified* was re-checked on this lane's base (main 64a9df04; same compiler code as 7ba50946) with the command shown; probes ran the main release binary (`caiman-proto`, built at 7ba50946) on small programs under the git-ignored `scratch/p157/`. Prior-art lines are from general knowledge; no source was fetched in this session, so every one is *unverified*.

## 1. The answer in five lines

1. `import std.data;` replaces `include "std/data.cm";` one for one. It stays a loader line, like `include` today, so the parser's 30 keywords stay 30; the one directive word changes from `include` to `import`, and lane 158 makes the ratchet count it.
2. Each file is parsed on its own. Error lines count in the file, and names are resolved, not matched on tokens. Two packages may define the same name.
3. The manifest `exposes` list is the only visibility system. This supersedes the `pub`-exports wording of DECISIONS 12.3 (accepted in 13.1: "`pub` exports named in the interface file"; private by default and declared inter-package dependencies stay core), 13.3 (`pub` as the visibility level; the two levels stay, as not-exposed and exposed) and the `pub` form of S1 accepted in 13.2 ("`pub` exports a type name only; fields need `pub(fields)`"; the opaque-type rule stays, as manifest `opaque`), as 103.42 requires. It amends 19.18 ("a file is one package"): a file is a module of its package, a namespace only, with no module-level privacy (13.3's rejection of a module level stays). `pub` keeps one meaning, "this function's effects are declared and checked". It is not written on types any more.
4. Aggregates need no keyword, as DECISIONS 103.42 decided. Lane 159 adds two manifest keys: `opaque` (outside its package the type is a name only) and `aggregates` (opaque, and it holds no other aggregate by value). Both reuse E0706. `Id[T]` waits for generic structs.
5. Budgets: keywords 30 to 30, contextual words 12 to 12, error codes 106 to 102 (planned for lane 158; at most 106 whatever happens), warning codes 14 to 14. This lane leaves calculus plus concepts at 8309 words, and lanes 158 and 159 lower it.

## 2. Facts re-checked (commands shown)

| Id | Fact | Command | Result |
|---|---|---|---|
| F-a | `include` is a line directive, not a keyword | `sed -n 446,450p prototype/src/parser.rs`; `grep -n 'strip_prefix("include' prototype/src/main.rs prototype/src/pkg.rs` | verified: KEYWORDS has 30 entries, neither `include` nor `import`; main.rs:330 (`expand_includes`) and pkg.rs:368 (`include_target`) strip the line before lexing |
| F-a2 | `import` is not accepted today | probe `import acct;` then `fn main()` | verified: `parse error at line 1: expected `fn`, found `import`` |
| F-b | The error line counts the expanded source | probe: `include "std/data.cm";` then a type error on line 3 | verified: `E1401 ... at line 1331`; the same program without the include says `line 3`; `wc -l std/data.cm` = 1329; LANGUAGE_GUIDE.md:21 still says 1183 (stale) |
| F-c | 261 tracked `.cm` files use `include` | `git ls-files '*.cm' \| xargs grep -l '^[[:space:]]*include "' \| cut -d/ -f1 \| sort \| uniq -c` | verified: prototype 178, tools 38, examples 17, lanes 15, bench 9, std 3, broker 1 (330 include lines). Only 9 different targets, all names without `-`, `..` or a digit first: std/data (169 lines), std/io (79), std/sync (42), std/json (18), std/frame (14), geom/geom (3), broker/broker (3), shapes/shapes, stats/stats |
| F-c2 | Some programs see std/data.cm only through another std file | for each file that includes std/io, std/frame or std/json, check that it does not include std/data | verified: 84 files. std/io includes data; std/frame and std/json include data and io |
| F-d | Two visibility systems | `sed -n 172,196p prototype/src/pkg.rs`; probe package `acct` (exposes `Account`, `open`, `helper`) used from `app` | verified: `helper` (not `pub`) is callable from `app` because it is exposed; `secret` (`pub`, not exposed) is `E1501`; so `pub` gives no visibility across packages. 2728 `pub fn` lines; only 4 `pub struct` or `pub enum` lines (examples/guide/pkg_demo/shapes and three copies in lanes/done/036-*) |
| F-e | R-VIS-1 to R-VIS-6 describe a `pub`-based system | `sed -n 334,372p docs/spec/CORE_CALCULUS.md`; `git grep -c E070[1-6] -- prototype/src` | partly corrected: E0701, E0703, E0705 and E0706 have no emitter, but **E0702 (R-VIS-2) is built**: probe `struct Inner`, then `pub fn mk(): Inner` gives `E0702` (types.rs:905, rule_tests.rs:347, mutation_tests.rs:531). E0701 to E0703 overlap E1501, E1505, E1502 and E1503 |
| F-e2 | Grammar plans `import`, `as`, `pub(fields)` | `grep -n '"as"\|ImportItem\|Vis ' GRAMMAR.ebnf` | verified: GRAMMAR.ebnf:81 `Vis`, :88-90 `ImportItem` and `ImportName`; `as` is used only by imports |
| F-f | Package references are found on tokens | `sed -n 386,412p prototype/src/pkg.rs` | verified: `is_ref` counts an uppercase identifier that does not follow `.`, and a lowercase one followed by `(`; `shadowed` (lane 132, B-227) masks locals. Probe: two packages that both define `open` give `E1402 open is defined twice at line 5` (an expanded line again) |
| F-g | B-450: W1412 is now E1416; `--unqualify` does not exist | probe `match c { red => 1, Blue => 2 }`; `caiman-proto --unqualify x.cm`; `git grep -n unqualify -- prototype/src` | verified: `E1416` with a `help:` line; `unknown option `--unqualify``; 0 hits. LANGUAGE_GUIDE.md:278 still says `W1412` (stale) |
| F-h | No aggregates, no identity type, no generic structs | probe `struct Id[T] { raw: Int }` | verified: `parse error at line 3: expected `{`, found `[``. Lane 035 generics cover functions only (parser.rs:191), so a std `Id[T]` cannot be written today |
| F-i | Construction is not checked across packages | probe: `app` builds `Account { id: 7, balance: 1000000 }` and writes `b.balance = 99` on a value from `acct` | verified: prints `1000000 99 2`, no error |
| F-j | Counts on the base | `python3 tools/complexity_ratchet.py`; `cat docs/spec/CORE_CALCULUS.md docs/spec/CONCEPTS.md \| wc -w` | verified: keywords 30, contextual words 12, error codes 106, warning codes 14 (W1501-W1505, W1601-W1605, W1608-W1611); 8309 words, the same as at 7ba50946 |

## 3. Study S-1 to S-5 (scoped to visibility, import and aggregates)

The mechanism-study skill was not run. The rows below come from general knowledge and were not checked against sources in this session, so all are *unverified*. The study did not need more than these five systems.

| Row | System and mechanism | Verdict | Why, for Caiman | Evidence |
|---|---|---|---|---|
| S-1 | Rust: module tree, private by default, `pub`, `pub(crate)`, `pub(super)`, `pub(in path)`, `use`; no export list in the manifest | **remake** as one level (exposed or not); **drop** the graded levels | each graded level is one more visibility word; Caiman's package is the unit, so one level is enough | unverified (general knowledge) |
| S-2 | Go: package = directory, `import "path"`, qualified `pkg.Name`, export by capital letter, `internal/`, no import cycles | **port** import by path, qualified access as the way to resolve clashes, no cycles (E1503 has it); **drop** export by capital letter | Caiman already uses capitals for types and variants (R-MAT-5), so case cannot carry visibility | unverified (general knowledge) |
| S-3 | Haskell: one export list in the module header, import lists, `qualified`, `hiding` | **port** the single export list, which `exposes` already is; **defer** import lists, `qualified` and `hiding` | one list in one place is the reviewable contract; import lists need `as` or braces (+1 word or +1 production) | unverified (general knowledge) |
| S-4 | Scala: `private[pkg]`, `protected[pkg]` | **drop** | it is a second axis of visibility, which is what B-229 removes | unverified (general knowledge) |
| S-5 | DDD aggregates (Evans, Vernon): other aggregates by identity only, one aggregate changed per transaction, construction through the root or a factory | **remake** the construction rule as manifest `opaque` and identity-only references as manifest `aggregates`; **defer** `Id[T]` (no generic structs, F-h) and one aggregate per transaction (no transaction construct) | no keyword (ARCHITECTURE_RULES_DESIGN 4.5 cuts it); opt-in, so no type must grow a factory (the trap of ARCHITECTURE_RULES_DESIGN section 5, item 5) | unverified (general knowledge) |

## 4. Chosen syntax

### 4.1 `import` (lane 158)

One form: `import a.b;` on a line of its own, before the first item. The path is dotted identifiers. `a.b` names the file `a/b.cm`, found with the include search of today (relative, searched in the parent folders, no `..`; lane 068). No `as`, no `{...}` lists, no re-export.

- A file sees its own items and the items of the modules it imports. Imports are not transitive.
- A module of another package shows only the items that its manifest exposes. A module of the same package shows all its items.
- A bare name that more than one visible module defines is `E1402` (unresolved name). The message names the modules and the fix, `data.vi_new`.
- `m.name` is the qualified form. `m` is the last segment of the import path. A local named `m` hides the module in its scope, as any local hides an item.
- Two imports with the same last segment are `E1402` at the second one. Without `as` the clash cannot be renamed (deferred, section 7).
- An imported module of a package that `depends` does not list is `E1502`. A missing file is the same coded-less loader error as a missing include today.

```
// ok: app/main.cm (package app, depends = ["std", "shapes"])
import std.data;
import shapes.shapes;

fn main() {
    var areas = vi_new(4);
    discard vi_push(areas, area(Shape::Circle(2)));
    print(data.vi_get(areas, 0));      // qualified form, same item
}
```

```
// fail: two imported modules both define `open`
import acct.acct;
import geo.geo;
fn main() { print(open(1)); }   // E1402: `open` is defined by acct.acct and geo.geo; write `acct.open` or `geo.open`
```

```
// fail: error lines count in the file
import std.data;
fn main() {
    let x: Int = "s";           // E1401 ... at line 3 of app/main.cm (today: line 1331)
}
```

### 4.2 One visibility system (lane 158)

- An item may be used from another package only if that package's manifest lists it in `exposes` (`"*"` means all). This is E1501, as today, but checked on resolved names.
- An exposed item's signature may name only exposed types of its own package, or types of a package in `shared`. This is E1505. It now also covers a non-exposed type of the same package, which today's E0702 covers for `pub`.
- `pub` on a function means "effects declared and checked", exactly as today. It says nothing about visibility.
- `pub struct`, `pub enum` and `pub type` are no longer accepted. The parse error names the fix: list the type in `exposes`. The rewrite tool deletes the 4 uses.
- The default package `main` (no manifest) has no boundary, so it has no visibility rule. E0702 is gone there. Lane 447 (B-869, DECISIONS 117.447) reads this for the user side too: a file of the default package is not checked as a user of the packages it imports, so it gets no E1501 and no E1502 for a use of a package item (the `@foreign(lib:)` rule of lane 221 is not a use), also for a method call through a trait that a package does not expose; the alternative of checking `exposes` for it is recorded there with its reversal trigger.

```
// ok: acct/caiman.toml   package = "acct"   exposes = ["Account", "open"]
struct Account { id: Int, balance: Int }
pub fn open(id: Int): Account { Account { id: id, balance: 0 } }
fn audit(a: Account): Int { a.balance }      // private: not in exposes, effects inferred
```

```
// fail: the same package with exposes = ["open"]
pub fn open(id: Int): Account { ... }        // E1505: exposed `open` names `Account`, which acct does not expose
```

### 4.3 Aggregate rules (lane 159)

Two optional manifest keys, which ARCHITECTURE_RULES_DESIGN section 2 item 4 and item 5 already proposed.

- `opaque = ["Email", "Account"]`: these types are exposed as a name only. Outside the package it is `E0706` to write a literal of the type, read or write one of its fields, or name a variant or field in a pattern. Only exposed functions make or inspect the value. This is the construction rule.
- `aggregates = ["Account"]`: these types are opaque, and no field holds another aggregate by value. The check looks through plain structs, enum payloads and type arguments (`Option[Order]`, `Vec[Order]`). A type may hold itself. Another aggregate is referred to by an id the author chooses (an `Int`, or `struct OrderId { raw: Int }`). It is also `E0706`, and the message names the case.

```
// ok: bank/caiman.toml   exposes = ["open", "deposit", "balance"]   aggregates = ["Account"]
struct Account { id: Int, owner: Int, balance: Int }   // owner is a customer id, not a Customer
pub fn open(id: Int, owner: Int): Account { Account { id: id, owner: owner, balance: 0 } }
```

```
// fail, in package app:
let a = Account { id: 1, owner: 2, balance: 1000000 };  // E0706: `Account` is opaque outside package bank; use bank's `open`
// fail, in package bank with aggregates = ["Account", "Customer"]:
struct Account { id: Int, holder: Customer }           // E0706: aggregate `Account` holds aggregate `Customer` by value; hold its id
```

## 5. Name resolution: from tokens to resolved names (F-f)

Today main.rs `expand_includes` pastes every file into one text. Then pkg.rs reads the files a second time and guesses references from tokens (`is_ref`, `shadowed`). Lane 158 changes this:

1. **Loader.** It reads the `import` lines, builds the module graph (files as nodes), and parses each file on its own. Every item and diagnostic carries its file and its line in that file. `allocs::LineMap` already maps expanded lines to files for allocation sites (main.rs `expand_includes`). The loader makes that mapping unnecessary: there is no expanded text any more.
2. **Resolver.** It is one pass over the per-file ASTs. It resolves every use of a top-level name to (package, module, item) using the visibility rules of 4.1 and 4.2. Then it gives each item a unique internal name when, and only when, two modules define the same name (for example `acct$open`). It rewrites the uses to that name and joins the ASTs into the one `Program` the checker, MIR and C back end take today. The rest of the compiler does not change. Internal names never appear in messages; messages print `acct.open`.
3. **Package checks** E1501, E1502, E1505 and the W15xx fan-in and fan-out lints are computed on the resolved references. `is_ref` and `shadowed` are deleted. The lane 132 tests `ref_1_*` (pkg_tests.rs) stay as regression tests, together with one new test where two packages define the same name. The PACKAGES.md limit "two packages cannot define the same name" is removed.
4. `--emit-contexts` counts resolved names. Its output format does not change.

## 6. What happens to R-VIS-1 to R-VIS-6, GRAMMAR.ebnf and CONCEPTS.md

| Rule or production | Fate | Lane |
|---|---|---|
| R-VIS-1 (private by default; only `pub` items cross) | **rewritten**: only items in `exposes` cross. The code is E1501; E0701 is merged into the E1501 row | 158 |
| R-VIS-2 (interface lists `pub` items; `pub` signature mentions only `pub` types) | **rewritten**: an exposed signature names only exposed or shared types. The code is E1505; E0702 is merged into the E1505 row, and the export list is the manifest's `exposes` (the compiled interface file of DECISIONS 12.5 item 4, 33.11 and 41.3 is unchanged) | 158 |
| R-VIS-3 (declared dependencies, test-only dependencies separate) | **kept**, with code E1502 (E0703 merged); test-only dependencies stay planned | 158 |
| R-VIS-4 (no cycle) | **kept**, with code E1503 | 158 |
| R-VIS-5 (`pub use` cannot widen) | **removed**: there is no re-export; the E0705 row is deleted | 158 |
| R-VIS-6 (`pub(fields)`) | **rewritten** as the `opaque` and `aggregates` rule of 4.3, code E0706, in no more words than today's 58 | 159 |
| GRAMMAR.ebnf `ImportItem` | **rewritten** to `"import" , Ident , { "." , Ident } , ";"`, with a comment that the loader handles it before lexing | 158 |
| GRAMMAR.ebnf `ImportName` | **removed** (productions 127 to 126); `as` leaves the planned Keyword list, its only user being imports | 158 |
| GRAMMAR.ebnf `Vis` | **rewritten** to `"pub"` on `FnItem` only (no `(fields)`) | 158 |
| CONCEPTS.md row 5 "Packages and `pub`" | **rewritten** as "Packages and `exposes`" | 158 |
| CONCEPTS.md row "Visibility re-exports" | **removed** | 158 |

Calculus words: this lane changes neither file (8309 words). Lane 158 removes R-VIS-5 (32 words) and the `pub` wording, and lane 159 keeps R-VIS-6 at or under 58 words, so each lane is net zero or negative.

## 7. Budgets (D3)

| Measure | Base | After 158 | After 159 | How it is counted |
|---|---|---|---|---|
| Reserved keywords (parser.rs KEYWORDS) | 30 | 30 | 30 | `import` is not added to KEYWORDS: the loader strips the line before lexing, as it strips `include` today |
| Directive words (new ratchet row, lane 158) | 1 (`include`, uncounted today) | 1 (`import`) | 1 | lane 158 adds a `directive_words` row to tools/layers/complexity_counts.tsv, counted from the loader's directive table, in the same commit that removes `include`. Reserved spellings overall: 30 + 12 + 1 before and after |
| Contextual words | 12 | 12 | 12 | no `as`, no `fields`, no `qualified` or `hiding` |
| Error codes | 106 | 102 planned (E0701, E0702, E0703 merged; E0705 removed) | 102 | new cases reuse E1402, E1501, E1502, E1505 and E0706 (106.150 policy); at most 106 even if lane 158 merges none |
| Warning codes | 14 | 14 | 14 | B-450's per-package lint is a `--unqualify --check` report, not a W code |
| Manifest keys (not ratcheted) | 5 | 5 | 7 (`opaque`, `aggregates`) | configuration, not language; stated so the cost is visible |
| Calculus plus concepts words | 8309 | at most 8309 | at most the value after 158 | `cat docs/spec/CORE_CALCULUS.md docs/spec/CONCEPTS.md \| wc -w` |

## 8. Migration plan (lane 158)

**Order: std first, then callers, in one lane.**

1. **std first.** The 3 std files that include (io, frame, json) get `import std.data;` and `import std.io;`. Each include line becomes one import line, so line numbers inside std files do not change. prototype/tests/std_mutations.json cites std-file lines, so it is expected to stay valid (unverified until lane 158 runs `tools/std_mutate.py`).
2. **Rewrite tool.** `caiman-proto --rewrite-imports <file|dir>` is owned by lane 158. Each `include "a/b.cm";` becomes `import a.b;`. It adds the direct imports that a file used only through another file (84 files see std/data.cm only through io, frame or json, F-c2), using the resolver's references. It deletes `pub` before `struct`, `enum` and `type`. A `--check` mode exits 1 if anything would change, and the gate runs it once on the whole tree.
3. **Callers.** The 258 non-std files: prototype 178, tools 38, examples 17, lanes 15, bench 9, broker 1. Also the include lines inside text program sets (tools/child_test/programs*/L3.txt: 9, 9, 9 and 7 lines), and the programs written inside Rust tests (prototype/src/pkg.rs, pkg_tests.rs, main.rs, cgen.rs, prototype/build.rs). Rust test sources are edited by hand, not by the tool. tools/fuzz/gen.py, tools/layer_check.py, tools/rt_core_annotate.py and tools/security/fuzz_pkg.py write `include` into the programs they generate, so they are edited too.
4. **`include` is removed** in the same commit as the last caller, and the ratchet's directive row is recorded at 1.
5. **lanes/ and bench/ records.** Programs under lanes/done/ and bench/ results are records. They are rewritten only if the corpus or a gate step compiles them. A record that is never compiled keeps `include`, with a note in its handoff. Lane 158 decides per directory, using `git grep -l` over the gate scripts.

**Error-line effect (F-b).** After the change, every diagnostic gives the line in the file where the error is, together with the file. The 1331-for-3 shift disappears. Any expectation that holds an expanded line number breaks on purpose and must be regenerated.

**Files lane 158 must regenerate or edit, and the command that finds them:**

| Class | Find with | Action |
|---|---|---|
| `.cm` files with `include` | `git ls-files '*.cm' \| xargs grep -l '^[[:space:]]*include "'` (261) | rewrite tool |
| Program sets in text files | `git grep -l '^[[:space:]]*include "' -- 'tools/child_test/*.txt'` (4) | rewrite tool; protocol rule below |
| Rust tests and tools that write includes | `git grep -l 'include \\"\|include "' -- 'prototype/*.rs' 'tools/*.py' 'tools/*.sh'` | hand edit |
| Expectations with expanded line numbers | `git grep -lE '(line \|:)1[0-9]{3}\b' -- '*.expected' '*.msg' 'prototype/src/*_tests.rs' prototype/tests tools/child_test` (today 7 child-test keys `tools/child_test/key/**/L3/f0[135].msg`) | regenerate with `tools/child_test/make_keys.py` |
| Guide example outputs | `ls examples/guide/*.expected examples/guide/pkg_demo/expected.txt` | re-run `tools/guide_check.sh`; these hold stdout only, so no change is expected (unverified) |
| Guide and excerpts | `git grep -n 'include\|1183\|W1412' -- docs/spec/LANGUAGE_GUIDE.md tools/child_test/excerpts*` | fix LANGUAGE_GUIDE.md:21 and :278, plus the include mentions in the text. The child-test excerpts change only in a new dated section of bench/child_test/PROTOCOL.md (lane 046 rule); the old excerpts and the raw results under bench/child_test/raw/ stay as records |
| Generated docs and counts | `python3 tools/core_map.py --check`, `python3 tools/matrix_gen.py --check`, `python3 tools/complexity_ratchet.py` | the merge train regenerates them |

## 9. Lane 158 and 159 scope

### Lane 158: `import`, one visibility system, B-450

**In**
- The loader, the per-file lines, the resolver and the internal names (sections 4.1 and 5).
- E1501, E1502, E1505 and W15xx on resolved names. `is_ref` and `shadowed` are deleted; two packages may define the same name.
- The visibility merge (4.2). E0701, E0702, E0703 are merged and E0705 is removed in ERROR_CODES.md, so codes go 106 to 102. `pub` on types is removed.
- The rewrite tool and the whole migration (section 8). `include` is removed, and the ratchet gets its `directive_words` row.
- R-VIS-1 to R-VIS-5, GRAMMAR.ebnf, CONCEPTS.md and PACKAGES.md (section 6).
- **B-450, re-checked on main.** The W1412 half is done: E1416 is emitted (probe, F-g), and LANGUAGE_GUIDE.md:278 still says W1412, so that line is fixed here. Still to build:
  - the `--unqualify` pass, which rewrites a qualified variant pattern to the unqualified form when it is a local or prelude enum;
  - the per-package rule "unqualified for local and prelude enums, qualified for foreign", as `--unqualify --check` (exit 1 and a list), not a W code (warnings stay 14).
  The resolver is what tells a local enum from a foreign one, so B-450 belongs here.
- Fix LANGUAGE_GUIDE.md:21 (the 1183 sentence is deleted).

**Out**
- Aggregates, `opaque` and R-VIS-6 (lane 159).
- `as`, import lists, `hiding`, re-exports, whole-package `import p;`, and qualified-only access.
- Renaming `pub`, and the rule that an exposed function must be `pub` (B-742, section 10).
- Dead-item removal (B-096, below), `layer` inference (doctrine action 9, second half), and any compile-time claim.

**Risk:** this is the largest change since lane 018. Every corpus program goes through the new loader, so a wrong resolution changes behaviour silently. The guard is a differential run before and after over the whole corpus: same verdict, same output, interpreter and C. More than 5 files changing verdict stops the lane (the same trigger as lane 132 L3).

### Lane 159: aggregates (B-226)

**In**
- The manifest keys `opaque` and `aggregates`, parsed in pkg.rs, with E1506 when a key names an item that is not defined.
- The construction rule: no literal, field read or write, or pattern of an opaque type outside its package.
- Identity-only references: no field holds another aggregate by value, looking through plain structs, enum payloads and type arguments.
- Both are E0706, and the message names the case. R-VIS-6 and its ERROR_CODES row are rewritten.
- Tests: an ok and a fail case for each rule, and a mutant per rule.
- One dogfood use: `broker` or `examples/guide/pkg_demo` gets one opaque type.

**Out**
- `Id[T]`: it needs generic structs, F-h. Its reversal trigger is in DECISIONS 116.157.
- One aggregate per transaction (no transaction construct).
- The repository-per-aggregate rule (needs traits across packages).
- Any `aggregate` keyword.

**Risk:** opacity makes field access a function call across packages. Lane 159 has to check that the broker or the demo does not grow boilerplate getters, and count them: more than 3 getters per opaque type is the ceremony signal of ARCHITECTURE_RULES_DESIGN section 5, item 5.

### Related items

- **B-096** (textual include re-emits whole modules). `import` does not close it. The resolver knows which items are reachable, so dead-item removal becomes a small later lane. Lane 158 does not do it, so the C output keeps its size. B-096 stays open with that note.
- **B-552** (study for pending decisions). The scoped part for visibility, import and aggregates (S-1 to S-5, unverified, general knowledge) is done here. Still open: the C-language mechanisms, and the FFI part, which goes to lane 183. A sourced re-check of S-1 to S-5, if a later decision needs one.

## 10. Open points (not blocking)

- **Exposed but not `pub`.** Should an exposed function have to be `pub` (effects declared at the package boundary)? Today its effects are inferred. This is new backlog item B-742, to be decided with the `effects` key of the architecture-rules lane A. It is not done in 158.
- **`pub` may mislead once it no longer means visibility.** A rename waits for data (reversal trigger in 116.157).
- **Messages print `error: error[E1501]`** with a doubled `error:` (probe, F-d) on the package path. This is cosmetic; lane 158 touches the same code and can fix it (B-743).
