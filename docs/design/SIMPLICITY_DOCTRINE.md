# Simplicity doctrine

Status: draft
Area: language design
Covers: docs/spec/LANGUAGE_GUIDE.md, docs/spec/CORE_CALCULUS.md, prototype/src/parser.rs, prototype/src/lexer.rs

Owner direction: as simple as Go, richer and more expressive; a child who reads, writes and does arithmetic can use the first layers; scientific capability; nothing expensive to compile, understand, reproduce or write. Every number below was taken from the repository or from running `caiman-proto` on 2026-10-12. Prior-art facts are from memory and labelled (unverified).

## 1. What "as simple as Go" means

Go's choices (unverified, from memory): 25 keywords, one loop (`for`), no overloading, no implicit conversions, structural interfaces, errors as plain values, `gofmt` so there is one layout, a compiler fast enough that nobody waits, a spec of roughly 30,000 words readable in an afternoon. Go is small in **concepts a reader must hold at once**, and a beginner meets nothing by accident.

Hickey's distinction (unverified attribution): *simple* is "not interleaved", *easy* is "near at hand". Go's concepts are orthogonal: a value, a function, a type, an interface, a goroutine, a channel, each with one child sentence. The felt complexity of Scala, Rust and C++ comes from features that interleave: Scala implicits (a call's meaning depends on invisible scope), Rust lifetimes (a type's meaning depends on where a value was born), trait coherence and the orphan rule (whether an `impl` is legal depends on which crate you are in), C++ templates and macros (two languages inside one), operator overloading (a `+` whose meaning depends on a library). The rule they break: **a line means what it says, with no hidden dependency on something far away.**

From this: progressive disclosure (no concept before the program needs it), one obvious way (no second spelling), small orthogonal concepts, defaults right for the common program, and error messages in the vocabulary of the program that produced them.

## 2. Caiman today, measured

| Measure | Caiman today | Go (approx., unverified) |
|---|---|---|
| Reserved keywords, prototype (`parser.rs` `KEYWORDS`) | 25 | 25 |
| Contextual words the prototype also recognises (`arena budget borrow unique type closes on_unwind deadline in mut self convert`) | 12 (37 words with meaning) | about 40 predeclared identifiers |
| Keywords in the proposed full grammar (`GRAMMAR.ebnf` `Keyword`) | 48 | 25 |
| Token kinds (`lexer.rs` `Tok`) | 40 | similar |
| Grammar productions (`GRAMMAR.ebnf` rules) / prototype parse functions | 119 / 17 | spec has about 130 productions |
| Expression kinds / statement kinds / pattern forms (`parser.rs`) | 22 / 12 / 3 | n/a |
| Core calculus | 7,198 words, 116 rule ids in 23 families (R-OWN alone 27) | spec about 30,000 words |
| Error codes (`docs/spec/ERROR_CODES.md`) | 106 (roughly 60 implemented) | no code scheme |
| Ownership vocabulary a reader meets | 14 words: unique counted arena resource borrow own var shared slice handle clone move region budget | 0 (pointer, value) |
| Guide | 7,727 words, 1,136 lines, 19 sections, 17 runnable examples | Tour of Go: comparable |
| Diagnostic noise on the vector/map example (`note:` lines on stderr) | 106 | 0 |
| Integer types | 9, no float, `Int8 + Int` rejected | 11 plus floats, same no-mixing rule |

Concepts a newcomer must hold to write the three first programs from the guide (hello with arithmetic, a function, an enum with `match`): `fn`, `main`, `pub` (the guide tells them to write it), `print`, `let`, `Int`/`Str`, call, tail expression without `;`, `var`, `while`, `if`/`else`, `enum`, `Enum::Variant`, `match`, `=>`, `_`, the trace lines `step N: riverflow 0 prints:` and `note:` lines they must learn to ignore. That is 17 concepts, 5 of them accidental (`pub`, trace, notes, `::`, the tail rule). Go's equivalent is about 10. Run facts (probes in this session): `fn main() { print(2 + 3 * 4) }` prints `14` but with a `note:` line and the trace prefix; `fn area(r: Int): Int = 3 * r * r;` is a parse error; `3.14` is a parse error; `match n { 0 => .. }` is a parse error (no literal patterns); `"hi " + name` is `E1401 expected integer, found String`; `if c { return 1; } -1` parses as subtraction (lane 028 F6).

New concepts per queued lane: 035 adds 3 keywords (`trait`, `dyn`, `sealed`), bounds `[T: Ord]`, function types with modes, `Registry[K, F]`, 4 codes; 037 adds 1 keyword (`is`, with contextual `not`), unqualified variants, 3 codes; 038 adds 0 syntax; 039 adds 3 keywords (`test`, `expect`, `require`) plus `cases`, `compile_fail`, `outcome`; the full docs/design/TESTING_DESIGN.md adds 5 keywords and about 12 contextual words (`fixture teardown scenario step checkpoint branch snapshot lint bench for any scope`). Lanes 025, 026, 027, 029, 033 add no syntax.

**Verdict.** The core is not too big: 25 keywords equals Go. The complexity is in three places: (a) the **ownership surface** that a beginner meets on the second program with `Bytes` (14 words, 27 rules, the alias rule and `E0102`); (b) the **planned grammar**, which doubles the keyword count to 48 and adds another ten words for testing; (c) **accidental noise**: trace lines, `note:` floods, `pub fn main`, `include` line-number shifts, `vi_`/`mi_` prefixes instead of a list type, no float, no string concatenation. (c) is the cheapest to fix and is what makes the language feel hard today.

## 3. Algebra as the foundation

A program means what you get by substituting. `let x = 2 + 3` is a definition, not a box. `fn double(x: Int) = x * 2` is an equation: `double(4)` is `4 * 2` is `8`. `if` and `match` are expressions, so a piecewise definition is a `match`. Precedence is school precedence and nothing else (`*` before `+`, parentheses win). `=` defines, `==` asks. Everything is a value. This is already mostly true of Caiman (immutable `let`, expression `if`, tail values, exhaustive `match`); the doctrine makes it the default surface and pushes everything that breaks substitution to a boundary.

What breaks the model in Caiman today, and the fix:

| Breaks substitution | Why | Keep the algebra surface by |
|---|---|---|
| Moves (`E0102` after `let c = b`) | a name stops meaning its value | only `unique`/`Bytes` values move; `Int Float Str Bool List Map` structs and enums are shared and never move (R-OWN-1 already says so). Moves appear only in Layer 4. |
| `var` and assignment | a box, not a definition | `var` stays (Go has it) but Layers 0 to 2 never need it; child sentence "a jar you can put a new number in". |
| Parameter modes (`borrow`, `var`, `unique`) | the meaning of `f(b)` depends on the signature | default parameter mode is *read* (today a plain `b: Bytes` parameter takes ownership and causes the most common blind-author error, 028). Before: `fn total(b: borrow Bytes): Int`. After: `fn total(b: Bytes): Int`; `var b: Bytes` to change it in place; `own b: Bytes` to take it. |
| Effects (`with Disk`) | a call means more than its value | inferred everywhere except on functions a package `exposes`; `main` inferred. Before: `pub fn main() with Disk, Spawn`. After: `fn main()`. |
| Resources, `close`, `on_unwind` | linear, must be consumed | library-author Layer; a beginner reads files through `read_file(path)?` which closes for them. |
| `discard`, unused `Result` | a value you must not ignore | keep (it is errors-as-values); message "this result must be used or thrown away". |

Sums and products: `sum(1..n)` and `product(1..n)` as functions now; the comprehension form `sum(i in 1..n) i * i` waits for closures (it is a closure in disguise) and is then `sum(1..n, fn(i) i * i)`, one form, not two.

### Where algebra conflicts with checked arithmetic and with Go, and the recommendation

1. **Math integers never overflow; `Int` is 64-bit and stops the program.** Recommendation: keep checked `Int` (a stop is the honest answer; silent wrap is the lie) and add `BigInt` in the standard library for exact arithmetic; the message is "the number got too big for Int (largest is 9223372036854775807); use BigInt". The child test includes one such program.
2. **`7 / 2` is `3.5` in school and `3` in Go.** Recommendation: Go's rule (`/` on `Int` is whole-number division, `%` the remainder; `7.0 / 2` is `3.5`), stated on the first page of Layer 0 with the child sentence "dividing whole numbers gives a whole number; the rest is `%`". Python 3's `//` split is one more concept; rejected.
3. **`-7 % 3` is `-1` (truncation) and `2` in math.** Recommendation: keep truncation (C, Go, Rust agree; the C backend is free), document, provide `mod(a, b)` for the non-negative form.
4. **Nine integer widths and no mixing.** Algebra has one number. Recommendation: Layers 0 to 3 see only `Int` and `Float`; the fixed widths exist for `Bytes`, wire formats and FFI, and conversion is one spelling, `convert[UInt8](n)` (docs/design/DATA_MODEL.md), never `as`.
5. **Floats break equational reasoning** (`0.1 + 0.2 != 0.3`). Accept it, as every language does; `Decimal` in the library for money and school arithmetic exercises.

## 4. Scientific capability that stays simple

Build in the language or standard library: `Float` (64-bit, v1, Layer 0), checked `Int` plus library `BigInt`, `Decimal` and `Rational` as library structs (Layer 3 reading), `Complex` as a struct with the four operators, `random(seed)` behind the existing `Rand` effect so every run is reproducible, basic statistics (`mean median stddev percentile`) over `List[Float]`, `Vector` and `Matrix` as library types with `+ - *` and `dot`, `transpose`, `solve` on small sizes in pure Caiman. Operators on library types need exactly four numeric traits (`Add Sub Mul Div`) from lane 035 and nothing else: no user-defined operators, no precedence changes, no `+=` on traits. Broadcasting is a function (`map2`, `scale`), not syntax. Units and dimensions as types: post-v1 (they need generic phantom parameters and good error rendering; cost is a lane and a calculus addition; measure the error-message quality first on `Vector`). Plots: FFI to an existing renderer, later. Automatic differentiation: the ML cherry, post-v1, as a library over `Float` with a tape, never a compiler feature.

Leave to FFI (`extern fn`, C ABI, 103.24): BLAS/LAPACK for large dense algebra, ONNX-class inference, image codecs. Performance stays native because the pure-Caiman types compile to C with no runtime between, and the FFI boundary passes `Bytes`/Arrow buffers without copies; the K-kernel suite (103.24) gets one numeric kernel (`K9` matrix multiply 256x256, pure Caiman vs BLAS vs Go) with a bar set before it runs.

## 5. The learning path in layers

Each layer is a subset of the language a program may contain with zero other concepts. Layer boundaries are a checkable property (section 7).

**Layer 0 (about 6 to 7): numbers and sentences.** Exposes: `fn main() { }`, `print`, `Int`, `Float` and `Str` literals, `+ - * / %`, parentheses, `let name = expr`, `//` comments. Child sentences: `print` says it; `let apples = 3 + 4` gives a number a name; `*` before `+`, brackets first. Example: `fn main() { let apples = 3 + 4; let pears = apples * 2; print("fruit:", apples + pears); }` prints `fruit: 21` (ran today, minus the noise). Compiler contract: no stderr output on success, no trace prefix, `main` needs no `pub`, `"hi " + name` works, a mistake produces only `unknown name`, `expected ... found ...` or `parse error` with the offending text and line, never a code from E01xx to E13xx.

**Layer 1 (about 8 to 9): a function is a machine.** Adds: `fn name(x: Int): Int = expr;` (one-expression form, new sugar; the block form with a tail value stays the general form), calls, `Bool`, `== != < <= > >=`. Child sentences: a function takes something in and gives something out; calling it is replacing `x` with what you gave; `: Int` says what kind of thing goes in (Go's rule; parameter types are never inferred, return type is inferred only for the `=` form). Example: `fn double(x: Int) = x * 2; fn main() { print(double(4), double(double(3))); }` prints `8 12`.

**Layer 2: choices.** Adds: `if c { a } else { b }` as a value, `match` with literal, variant and `_` patterns (literal patterns are a parse error today and must be added), `enum` without and then with payloads, unqualified variants (lane 037), `&& || !`. Child sentences: `if` picks one of two; `match` is a definition in pieces, one line per case, and the compiler checks you forgot none; an `enum` is a list of the shapes a thing can have. Example: `enum Sign { Neg, Zero, Pos }` with `fn sign(n: Int): Sign = match n { 0 => Zero, _ => if n < 0 { Neg } else { Pos } };`.

**Layer 3: lists and repetition.** Adds: `List[T]`, `Map[K, V]`, `for x in list`, `for i in a..b`, `var`, `while`, `break`, `continue`, `sum`/`len`/`push`, `Str` length and slicing. Child sentences: a list is numbers in a row; `for` does the body once per item; a `var` is a jar you can refill. Compiler contract: lists and strings never move, so no ownership code can appear; the worst error is `E0112` ("`x` was made with `let`; use `var` if you want to change it").

**Layer 4 and up (everything else, never seen by a beginner):** `Bytes`, parameter modes, `unique type`, arenas and budgets, `Result` and `?`, effects, riverflows and channels, resources, packages, traits, `dyn`, `Registry`, generics, tests, closures. Ownership vocabulary enters here and only here.

## 6. The doctrine, the budget, the admission test, the cut list

Principles: (1) a line means what it says; (2) the beginner sees `let`, `fn`, `if`, `match` and nothing about ownership or effects; (3) one spelling per idea; (4) safety rules stay, their surface shrinks (defaults and inference, annotations only at `exposes` boundaries or where the program needs them); (5) every feature has a child sentence of one or two lines or it does not ship; (6) the identity features (103.26: enum + exhaustive match, sealed traits, `dyn`, the function registry) are protected and must therefore be kept the simplest things in the language.

**Complexity budget (set before any lane spends it).** Reserved keywords at most 35 (25 today; 035 and 037 and a 3-word test syntax bring it to 32; the 48 of GRAMMAR.ebnf are over budget); contextual words at most 10; concepts before a first useful program (Layer 0) at most 7 and before Layer 2 at most 15; guide lines before the end of Layer 2 at most 150; calculus at most 9,000 words (existing cap); error codes at most 120 at v1 and every code reachable from a test; zero diagnostic lines on a successful compile; every feature's child sentence in the guide. A lane that exceeds a line of the budget must remove something first; the gate counts (section 7).

**Feature admission test (RFC-lite, required for every new keyword, form or code).** Child sentence (two lines). Three lines of example. What it replaces (which worse idiom disappears, with a count in the corpus). What it cannot do (the explicit non-goals). Cost measured: new keywords, productions, calculus words, codes, checker lines, compile-time delta on the corpus. Removal plan (how the corpus is rewritten if it is cut). Layer it lands in, and proof the lower layers' vocabulary is unchanged.

**Cut list (v1 surface).** `try { }` blocks (used once in the guide; a helper function does it); `own(x)` (0 uses in guide and corpus); `idempotent` and `nocancel` modifiers (post-v1 retry design); `static` replaced by `const` (one word); `unbudgeted ... reason`, `shield`, `timeout`, `blocking`, `scope`, `loop`, `defer`, `attribute`, `capability`, `wire`, `derive`, `unsafe`, `mut`, `Self`, `as` from the proposed keyword list (library calls or later layers; `derive` returns with 035 only if `==` on user types needs it, which today it does not); the `impl Error for E { code, retryable, personal }` boilerplate (all three fields default); the trace prefix and `note:` lines from default output; `include` with expanded line numbers (replaced by `import` with real names); the `vi_ mi_ vb_` prefix families (replaced by `List`/`Map` once 035 lands); `require` (one `expect` that stops the test); `fixture`, `scenario`, `step`, `checkpoint`, `branch`, `teardown` (ordinary functions and ordinary tests do this; see the audit).

## 7. The child test and the complexity ratchet

**Protocol, per layer, run at every release.** A fresh Haiku agent gets only the guide pages of that layer and the layers below (cumulative line cap: L0 40, L1 80, L2 150, L3 250), no compiler, no other files. Part A: predict the output of 10 short programs (L0: arithmetic and `let`, including one `/` and one `%`, one big-number overflow; L1: equation-style definitions and nested calls, "what is `double(double(3))`"; L2: `if`/`match` piecewise definitions; L3: list sums and loops). Part B: fix 5 broken programs given only the compiler's message (L0: a typo in a name, a missing bracket, `"a" + 1`; L2: a missing `match` arm; L3: assignment to a `let`). Judge by exact output and by compile-and-run of the fix. Bars, set now: L0 10/10 and 5/5; L1 9/10 and 4/5; L2 8/10 and 4/5; L3 8/10 and 4/5. Three independent runs; the bar is the median. When a human child is available, the same programs on paper; the agent score is the proxy until then. Results go to docs/measurements/MEASUREMENTS.md with the release tag and may never drop.

**Layer check (a gate tool, `tools/layer_check.sh`).** Each guide example carries `// layer: N`. For every example at layer N: (a) it compiles with zero stderr lines; (b) each of its one-token mutants (delete a token, rename an identifier, change an operator; about 20 per program) produces a message whose words all belong to the layer's vocabulary allowlist (`tools/layers/L0.words` and so on) and whose code is in the layer's code set (L0: parse, E1401, E1402; L1: + E1403; L2: + E1406, E1407, E1408; L3: + E0112, E1404, E1405, E1411, E1410). A word such as `borrow`, `unique`, `moved`, `effect`, `arena` or `riverflow` in a Layer 0 to 3 message fails the gate.

**Complexity ratchet (in the affected-only gate).** Counts, each with its current value recorded in the gate report: reserved keywords, contextual words, grammar productions, calculus words, error codes, codes reachable without a test, concepts before Layer 2, guide lines before the end of Layer 2, stderr lines on the guide corpus, child-test scores. A count may grow only with a DECISIONS entry naming the budget line it spends; the test scores and the stderr count may never regress. The report prints the ratchet next to the mutation kill rate, as 103.31 prints coverage.

## 8. Audit of every feature

Verdicts: ESSENTIAL (identity or safety, keep), JUSTIFIED (keep, surface already small), SIMPLIFY (keep, change surface), DEFER (not v1 surface), CUT.

| Feature | Verdict | Why, and the change |
|---|---|---|
| Enum with payloads, exhaustive `match` | ESSENTIAL | The owner's loved feature and the Layer 2 core. Simplify around it: literal patterns (missing today), unqualified variants (037), the bare-uppercase catch-all bug fixed (E1413). |
| Sealed traits, `dyn`, `Registry` (103.26) | ESSENTIAL, with a SIMPLIFY | At risk of becoming Scala: object safety, modes on `dyn`, closed worlds, effect bounds are nine rules for one feature. Keep the surface to three words (`trait`, `impl ... for`, `dyn`) and one adjective (`sealed`); `Registry[K, F]` is a library type with two constructors (`const` table, runtime table), not syntax. No blanket impls, no associated types, no higher-kinded parameters, no `where`, no specialization in v1. Child sentence: "a trait is a promise a type keeps; `dyn` is a box that holds any type that keeps it". |
| Generics `[T]`, bounds `[T: Ord]` | JUSTIFIED | Needed for `List[T]`; square brackets only; one bound syntax; monomorphized. |
| Ownership modes and `borrow`/`own` | SIMPLIFY | Safety is essential; the spelling is not. Default parameter mode is read; `var` to change; `own` to take; `unique` disappears from parameter position (`b: unique Bytes` today becomes `own b: Bytes` returning `Bytes`). Before: `fn stamp(b: unique Bytes): unique Bytes`. After: `fn stamp(own b: Bytes): Bytes`. `unique type` stays as a declaration-site word. `own(x)` call form: CUT. |
| Alias rule E0118 | ESSENTIAL | It is the memory-safety rule. Keep; rewrite the message: "`w` is being changed and read in the same call; put the read into a `let` first". Layer 4 only. |
| Effects and `with Disk` | SIMPLIFY | Inferred everywhere except `exposes` functions; `main` inferred. The five effect names stay (`Disk Net Clock Suspend Spawn`); capability handlers (`with_handler`, `capability` keyword) DEFER: the test seam uses the simulator by default (103.31), no syntax needed. |
| Riverflows, `spawn`, `yield`, `join`, `cancel` | JUSTIFIED | Already Go-shaped: `spawn f(x)` and `h.join()`. Default channel policy `Block` so `channel(2)` suffices; the four policies stay as an optional second argument. Add `try_recv` and a close signal (028's top two asks) as library functions. |
| Arenas and budgets | JUSTIFIED | `arena a budget N { }` is one form, one child sentence ("scratch paper you throw away at the end"); Layer 4. `unbudgeted ... reason`: CUT. |
| Packages and manifest | SIMPLIFY | Keep `package`, `depends`, `exposes`; infer `layer` from the dependency order (E1504 becomes a derived check); `shared` DEFER until a real need. `include` → `import` with names, so two packages can define `total`. |
| `Slice` | JUSTIFIED | A function `slice(b, off, n)`, no keyword; stays Layer 4. |
| `var` parameters | SIMPLIFY | Merged into the mode default above; `var b: Bytes` is the only way to change a caller's buffer. |
| E-code diagnostics | SIMPLIFY | Keep codes (tests and the matrix need them) but put the plain sentence first and the code last; the layer allowlist governs vocabulary; 106 codes with about 40 unimplemented is a documentation debt, so every unreachable code is marked `planned` in the table. |
| Test syntax (039, docs/design/TESTING_DESIGN.md) | SIMPLIFY | Keep: `test "name" { expect a == b; }` and `test "name" cases { table } { body }`. CUT `require` (a failed `expect` stops the test; Go's `t.Error` versus `t.Fatal` split is the thing people get wrong). DEFER `fixture`/`teardown` (a fixture is a function the test calls; ownership already forces cleanup through resource types), `scenario`/`step`/`checkpoint`/`branch` (a scenario is a test with comments; a `step "name"` label can be a plain string in `expect`), `for any` properties and `snapshot` (042, as planned), `bench`. Net: 3 keywords (`test expect cases`) instead of 5 plus 12 contextual words. |
| Pattern forms: `is`, `is not`, unqualified variants | JUSTIFIED | One conditional form; no `if let`/`while let`/let-else ever (103.29). Child sentence: "`x is Some(v)` asks and, if yes, names the inside". |
| `?` and errors as values | ESSENTIAL | Go's errors-as-values with less noise. Simplify the boilerplate: `impl Error for E` with no fields unless overridden; `Convert` stays as the one conversion mechanism. |
| Numbers | SIMPLIFY | `Int` and `Float` for Layers 0 to 3; fixed widths for `Bytes`/wire/FFI; one conversion spelling `convert[T](x)`; `widen` and the `cv_to_*` family become that one form. |
| `Str` | SIMPLIFY | Layer 0 needs `+`, `len`, equality, interpolation later; a `Str` that cannot be joined fails the first program. |
| Containers | SIMPLIFY | `List[T]`, `Map[K, V]` built in once 035 lands; the `vi_/mi_/vb_` families go to a `bytes_vec` module for the broker. |
| `try { }`, `own()`, `idempotent`, `nocancel`, `static` | CUT or DEFER | See the cut list; `static` → `const`. |
| Resources (`resource type ... closes`, `on_unwind deadline`) | JUSTIFIED | Library-author only (Layer 4); the guide shows `read_file` first and the raw file calls last. |
| Closures | DEFER (last phase, as planned) | When they come: one form, `fn(x) x * 2`, no capture annotations, no `move`; they enable `sum(1..n, fn(i) i * i)` and iterator chains. |
| Function types with parameter modes (035) | JUSTIFIED | Needed by `Registry`; the mode default above keeps most of them as `fn(Int): Int`. |

Where Caiman is already too complex, plainly: the parameter-mode table of guide section 7 (four spellings for "pass a buffer"), the ownership word list (14), the planned keyword list (48), the testing design (17 words for what Go does with `t.Run` and a slice), and the output noise. Which loved features put it at risk: traits and `dyn` (nine rules; keep the words to four and refuse associated types, blanket impls and specialization), and the registry if it grows a second syntax (keep it a library type). Enum + match is safe; it is the simplest thing in the language.

## 9. Top ten actions, in order

| # | Action | Cost | Lanes affected |
|---|---|---|---|
| 1 | Quiet output: no `note:` lines, no trace prefix by default (`CAIMAN_TRACE=on` to get it), `print` is plain stdout; `tools/guide_check.sh` and the judge drop their filters | 0.5 lane | 026 (oracle compares output), 028/036 (blind authors), 039 (runner output) |
| 2 | Layer 0 and 1 gaps: `Float`, `Str` `+` and `len`, literal patterns in `match`, `fn f(x: Int) = expr;`, `main` without `pub`, the unary-minus-after-block fix | 1 lane | 037 (patterns, grammar), 040 (matrix rows for the new rules), docs/design/DATA_MODEL.md |
| 3 | Diagnostics in layer vocabulary plus `tools/layer_check.sh` and the complexity ratchet in the gate | 1 lane | 026, 040 (gate), 036 |
| 4 | Parameter mode default read / `var` / `own`; `unique` leaves parameter position; corpus rewrite by tool | 1.5 lanes | 027 (flow moves), 038 (match moves), 035 (fn types carry modes), broker and std corpus |
| 5 | Effects inferred except at `exposes`; `main` inferred | 0.5 lane | 035 (effect bounds, H2), 039 (tests have inferred effects) |
| 6 | Test syntax cut to `test`/`expect`/`cases`; fixtures and scenarios as functions; `require` dropped | saves about 1 lane (041 shrinks) | 039, 040, 041 |
| 7 | `List[T]`, `Map[K, V]`, `Str` methods as built-ins over 035's generics; `vi_/mi_` demoted | 2 lanes | 035, 016 (std), 040 |
| 8 | Cut list applied to GRAMMAR.ebnf and docs/spec/CORE_CALCULUS.md (keyword list to at most 35; `static` → `const`; `try {}` and `own()` removed; `impl Error` fields default) | 0.5 lane | 035 (grammar), 029 (emitter touches `static`) |
| 9 | `import` replaces `include`: names per package, line numbers per file, `layer` inferred | 1 lane | 018 (bounded contexts), 025 (platform file lookup) |
| 10 | Child test per layer with Haiku, three runs, scores in docs/measurements/MEASUREMENTS.md; the arithmetic and equation programs written now, before action 2 ships, so the bar is set first | 0.5 lane | 036 (blind-author round 2 reuses the harness), 040 |

Actions 1, 2, 3 and 10 cost 3 lanes together and change how the language feels more than everything in the queue; run them before 035. Action 4 touches soundness and takes the Fable adversarial review 038 already has. Nothing above cuts an identity feature; it cuts the words around them.
