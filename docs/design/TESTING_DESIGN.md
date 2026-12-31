# TESTING_DESIGN: testing as a first-class feature of Caiman (DECISIONS 103.30)

Status: draft
Area: language testing
Covers: tools/gate.sh, prototype/src/rule_tests.rs, prototype/tests, docs/spec/CORE_MAP_SPEC.md

Author: Fable, 2026-10-12. Read: DECISIONS 103.30, 103.29, 103.22, 91.1, 70.8, 66.2, 47.1; lanes/done/037-FABLE-SYNTAX-REVIEW.md, 028-REPORT.md; docs/spec/LANGUAGE_GUIDE.md section 16; `rule_tests.rs`, `mutation_tests.rs`, `sim_tests.rs`, `tests/std_lib.rs`; `tools/gate.sh`, `tools/core_map.py`; docs/spec/CORE_MAP_SPEC.md, docs/generated/MATRIX.md; docs/design/DATA_MODEL.md, docs/spec/PACKAGES.md. Ran the bug program through `caiman-proto` (`area(Shape::Line)` prints 7 today, confirmed). All syntax below is provisional. Prior-art statements are from memory unless marked verified; none was verified against documentation during this pass.

## 0. What exists today, in one paragraph

The language has no test form: a test is a program that prints `PASS`/`FAIL` lines and `exit(1)`s, diffed against a `.expected` file (guide section 16, `tools/guide_check.sh`). The language is tested from Rust: `rule_tests.rs` (263 tests named `<family>_<n>_ok|fail_...`), `mutation_tests.rs` (near-miss programs rejected with an exact code), `sim_tests.rs` (seeded scheduler and disk faults), `tests/std/*.cm` with a `// expect: ok | run <text> | compile <E> | c-only ok` header run in both engines under ASan+UBSan, and `tools/std_mutate.py`. The matrix derives its rule rows *from test names*, so an untested rule has no row: the calculus names 123 rule ids, the matrix has 108 rows; docs/spec/ERROR_CODES.md defines 105 codes, the Rust tests assert 56. The catch-all bug walked through that gap: R-MAT-1 tested "unknown variant is rejected" for the qualified spelling only, and nothing enumerated every variant through every arm.

## 1. Prior art, judged on developer experience

| family | setup friction | failure message | locality | refactor safety | isolation and speed | 50-row tables | long scenarios | learnability |
|---|---|---|---|---|---|---|---|---|
| Go table tests, `t.Run`, testify, `go test -fuzz` | none; a slice of structs | poor by default (hand-written `got/want`); testify adds diffs | same package, `_test.go` | good (plain code) | per package process; `t.Parallel()` opt-in | struct per row with a `name` field; 50 rows fine | poor: copy-paste setup, no fixture graph | nothing to learn |
| xUnit `Theory`/`InlineData`/`MemberData`/`ClassData`; NUnit `TestCase`/`TestCaseSource` | attributes; `MemberData` is a static `IEnumerable<object[]>` | good library; row names from values | separate project | weak: `nameof` strings, `object[]` loses types | class fixtures, collections | `InlineData` unreadable past 10 rows; `MemberData` moves data away | class fixtures compose poorly | many attributes |
| pytest `parametrize`, fixtures and scopes, hypothesis | low; fixtures by parameter *name* | excellent: assertion rewriting shows sub-expression values | separate files | weak: fixture names are strings; a rename breaks silently | per test; function/module/session scopes; xdist | `ids=` readable to about 30 rows | best: fixtures compose, `yield` teardown, parametrized fixtures multiply tests | the fixture magic |
| Rust `#[test]`, rstest, proptest, insta, nextest | none; rstest `#[case]`; proptest strategies | `assert_eq!` prints both sides only | in-file `mod tests`, best locality | best: typed code | nextest: one process per test, parallel, timeouts | `#[case]` rows fine to 20, noisy at 50 | weak; builders by hand | low |
| ScalaTest, ScalaCheck, munit, weaver | ScalaTest: eight styles; munit: tiny | munit/weaver clue diffs | separate source set | typed | weaver parallel; ScalaTest serial | `forAll(Table(...))` reads well | weak outside `BeforeAndAfter` | the style zoo |
| QuickCheck, Hedgehog, tasty | type-class or explicit generators | Hedgehog: integrated shrinking, prints the shrunk input | separate | typed | tasty groups, parallel | n/a | state machines (`Command`) are the scenario model | medium to high |
| ExUnit, doctests | `describe`/`setup`; doctests from `iex>` lines | good diffs | doctests next to docs | moderate | one process per test, parallel | `for` over a list | `setup` context map; tags | low |
| Zig `test "name" { }` | none; a block in the source file | `expectEqual` prints both | same file as the code, stripped from release | typed | serial | by hand | by hand | lowest |
| Jest/Vitest snapshots, insta | one call | snapshot diff | inline snapshots next to the test | weak: drift; `--update` abused | fast | n/a | n/a | low; review discipline is the cost |
| Pact, contract tests | high (broker, provider states) | good | separate | n/a | slow | n/a | n/a | high |
| Hypothesis stateful, QuickCheck state machines, Jepsen generators | high: model, commands, preconditions | the shrunk command sequence is the best bug report there is | separate | typed | slow; shrinking dominates | n/a | the right model for many states | high |
| Deterministic simulation: FoundationDB, TigerBeetle VOPR | the system is written against swappable handlers | a seed reproduces the run | n/a | n/a | fast per run; sweeps run for hours | n/a | best scenario tool once the handler seam exists | low for authors |

Judgments that drive the design:

1. What authors keep is **plain code** (Go, Zig, Rust) and **parameters resolved by type** (rstest). What ages worst is stringly metadata (`MemberData(nameof)`, pytest fixture names, snapshot files nobody reviews).
2. The biggest failure-message win is **assertion rewriting** (pytest shows intermediate values of `clamp(-5, 0, 10) == 0`). Everything else prints `got/want` by hand. A compiler that owns the test form gets this for free.
3. Tables beat attributes past ten rows, and a **named row** is mandatory at fifty; Go's struct-per-row and ScalaTest's `Table` read well because the header is visible and columns are typed.
4. For "setup for many states", parametrized fixtures (pytest) and state machines (Hedgehog) win; class hierarchies (xUnit) lose.
5. Per-test process isolation (nextest, ExUnit) makes panics, leaks and sanitizer reports attributable; the C backend already runs each `tests/std` program as a process, so the cost is paid.
6. Deterministic simulation needs only a seed and handler swapping; the seeded interpreter (`sim_tests.rs`) and the postponed handler syntax (70.8) exist. The design must not invent a second mechanism.

## 2. Recommended design

Principles: tests are ordinary Caiman code in the same file as what they test, typed, with no strings resolved at run time; the compiler owns `test`, `expect` and the table form so it can rewrite assertions and derive metadata; every test is one unit addressable by a path (`file/test/row`) that runs in both engines as its own process in C; the simulator is the default world a test runs in.

### 2.1 Test blocks and expectations

```
fn clamp(n: Int, lo: Int, hi: Int): Int { if n < lo { lo } else { if n > hi { hi } else { n } } }

test "clamp keeps a value inside" {
    expect clamp(5, 0, 10) == 5;
    expect clamp(-5, 0, 10) == 0;
    require clamp(50, 0, 10) == 10;     // stops this test on failure; `expect` records and continues
}
```

`test` is a top-level item (Zig's form), compiled only by `caiman test`, stripped otherwise, allowed in any file including std and the guide examples. It is a function with no parameters (fixtures aside, 2.3), no return, effects inferred. `expect e` where `e: Bool` is a statement the compiler rewrites: on failure it prints the source text, then every sub-expression value (`clamp(-5, 0, 10) == 0` → `left: -5` ... `n = -5`), using the same `print` formatting; `expect a == b` on `Bytes` or `Str` prints a diff. `expect e is Pattern` (lane 037's `is`) reads naturally for enums: `expect parse("") is Err(Empty)`. Effects: a test body may declare `with Disk, Net`; tests run under the simulator handlers by default (2.6), so `with Disk` means the simulated disk unless the runner is told `--real`.

### 2.2 Case tables

```
test "parse_int" cases {
    | name          | s: Str   | want: Result[ParseError, Int] |
    | plain         | "12"     | Ok(12)                        |
    | negative      | "-3"     | Ok(-3)                        |
    | empty         | ""       | Err(Empty)                    |
    | bad digit     | "1x"     | Err(BadDigit(120))            |
} {
    expect parse_int(s) == want;
}
```

Rules: the first row is the header; `name` is mandatory and unique per table; every other column is `ident: Type` and binds a variable in the body; cells are expressions of the column type (`Err(Empty)` resolves against `Result[ParseError, Int]`, the 103.29 scrutinee-type rule, a reason to land it first). Each row is its own unit named `parse_int/bad digit`: filterable, its own process in C, reported separately. Fifty rows stay readable because the formatter aligns the pipes (cells are parsed as expressions, so a `|` in a string is fine). `cases from parse_cases()` with `parse_cases(): Vec[ParseCase]` covers xUnit's `MemberData` without strings.

Expecting an error is a column of type `Result`, as above. Expecting a panic or a diagnostic uses an outcome column:

```
test "bd_le bounds" cases {
    | name     | off: Int | n: Int | want: Outcome[Int]                   |
    | in range | 0        | 4      | Ok(255)                              |
    | past end | 14       | 4      | Panics("bytes index out of range")   |
} {
    expect outcome { bd_le(buf, off, n) } == want;
}
```

`Outcome[T]` is a std enum `{ Ok(T), Panics(Str), Cancelled }`; `outcome { e }` is a test-only form. A panic is uncatchable (exit 1), so the runner implements `Panics` by running the row in its own process in C and its own interpreter run, comparing exit status and message: no new runtime mechanism, exactly today's `// expect: run <text>` per row.

### 2.3 Fixtures as typed values

```
fixture fn tmp_log(): unique KvLog with Disk {
    let log = kv_open("log.bin")?;      // simulated disk under the runner
    kv_put(log, 1, "one");
    log
} teardown(log) {
    discard kv_close(log);
}

test "get after put" (log: unique KvLog) {
    expect kv_get(log, 1) == Some("one");
}
```

A test asks for fixtures by **parameter type and name**, both checked (unlike pytest). Modes follow the language: a `unique` or resource fixture is moved into the body, and `teardown` receives it back only if the body did not consume it (E0107 still demands a resource be closed on every path; `teardown` is where that happens). `defer { }` (DECISIONS 70.1, accepted, not built) covers in-body cleanup; `teardown` is the fixture-side `defer`. Counted fixtures are immutable and shareable. Scopes: `scope(suite)` builds once per file and hands tests a `borrow`; `scope(package)` once per run; default is per test; only counted fixtures may outlive a test (a shared unique value is an alias error). Fixtures compose by taking fixtures as parameters. Parameterized fixtures yield many states:

```
fixture fn store(state: StoreState): unique Store cases {
    | name  | state: StoreState |
    | empty | StoreState::Empty |
    | one   | StoreState::One   |
    | full  | StoreState::Full  |
} { build_store(state) }

test "put never corrupts" (s: unique Store) { ... }     // runs three times: put never corrupts/empty, /one, /full
```

A test that takes a cased fixture multiplies; two cased fixtures take the product, capped (an attribute `@pairs` picks pairwise instead of the product; later).

### 2.4 Scenario tests

```
scenario "log survives a crash" with Disk {
    let log = kv_open("log.bin")?;
    step "write two" { kv_put(log, 1, "a"); kv_put(log, 2, "b"); }
    checkpoint "written";
    branch "sync then crash" {
        kv_sync(log); sim.power_cut(); let r = kv_open("log.bin")?;
        expect kv_get(r, 2) == Some("b");
    }
    branch "crash before sync" {
        sim.power_cut(); let r = kv_open("log.bin")?;
        expect kv_get(r, 1) is None || kv_get(r, 1) == Some("a");   // the fault model decides
    }
}
```

A `scenario` is a `test` with named `step`s (failures name the step), `checkpoint`s (the simulator records its trace hash; the report names the last one passed), and `branch`es: each branch is a separate unit that re-executes the shared prefix deterministically, so the common setup is written once and the many-states problem becomes a tree, not N copies. This is the state machine written by hand; the generated version is 2.5.

### 2.5 Property-based tests

```
test "varint roundtrip" for any (n: Int in 0..1000000, pad: UInt8) {
    expect varint_decode(varint_encode(n, pad)) == Ok(n);
}
```

Generators are derived from types: the data model is closed (fixed-width ints, `Bytes`, `Str`, structs, enums, `Vec`, `Map`, `Option`, `Result`), so a derived generator exists for every type without user code; `in lo..hi` and `where` refine. Shrinking is integrated (Hedgehog's model: the generator carries its shrink tree, no separate shrinker to keep in sync). A failure prints the shrunk input, the seed and the replay line (`caiman test varint_roundtrip --seed 0x3f2a`). The runner's seed is the simulator's seed, so a property test under riverflows replays scheduling too. A stateful form (`for any (ops: Vec[Op])` over a derived enum of commands, compared to a model) needs no new syntax; it is a property over a sequence plus a scenario body.

### 2.6 Deterministic world: capability handlers

Tests run in the simulator by default: `Clock` is seeded and skewed, `Disk` has the lost-write and torn-sector model, `Net` the loss and delay model, `Rand` is the seed. This is `SimConfig` today, exposed as runner flags (`--seed`, `--loss`, `--torn`) and per test as attributes: `@sim(loss: 500, torn: true)`. Swapping a user capability (`Db`, `Clock`) in source waits for 70.8's handler syntax; when it lands the test form is `test "x" with Clock = FixedClock{t: 0} { ... }`, which is `with_handler` sugar, nothing more. Until then, tests replace dependencies the way the broker does: a function value or an enum of fakes. Every test with `Spawn`/`Suspend` runs under a seed sweep in the gate (`--seeds 1..8`), which is what `sim_tests.rs` does by hand.

### 2.7 Snapshot tests

`expect snapshot(value)` compares `value`'s printed form with `<file>.snap/<test path>.txt`; a missing snapshot fails and writes `.new`; `caiman test --accept <filter>` promotes. The review is the git diff of the `.snap` directory, and the gate rejects a commit that changes a `.snap` file without touching a non-snapshot file in the same package (a cheap guard against blind `--accept`). Inline snapshots (`expect snapshot(value) == """..."""`, insta style) are a later nicety.

### 2.8 Compile-fail tests

```
test compile_fail "a bare uppercase name that is no variant is an error" {
    enum Shape { Circle(Int), Line, Dot }
    fn area(s: Shape): Int { match s { Shape::Circle(r) => r, Dott => 7 } }
    //                                                       ^ E1413 no variant `Dott` in `Shape`
}
```

The body is a whole program; the test passes iff the front end rejects it with the marked code at the marked line and column (the caret under the token), and the message contains the text after the code if given. Markers live under the line, rustc UI style; both engines must reject identically (`--emit-c` included). `test lint "..."` is the same with a warning code. This replaces `rejects(src, "E0107")` strings in Rust with programs the formatter and the guide can show. A `test compile_fail` is a unit for the matrix (kind `unit`, rule derived from the code, 3.1).

### 2.9 Doctests, benchmarks, both backends, sanitizers

Doctests: a `///` doc comment code block with `// => <value>` lines is a test named `doc/<fn>`; the guide's fenced blocks already run through `guide_check.sh`, which the runner absorbs (`caiman test --docs docs/spec/LANGUAGE_GUIDE.md`). Benchmarks: `bench "name" { ... }` reuses the harness (fixtures, tables, seeds), reports instruction counts through the callgrind driver, and fills the core map's `hot=` field. Engines: `caiman test` runs every unit in the interpreter and in C and fails on any divergence of stdout, exit status and prints (differential is the default; `--engine interp|c` narrows for speed). Sanitizers: `--sanitize` builds C with `-fsanitize=undefined,address` and `detect_leaks=1`; the gate always passes it.

### 2.10 Why this form and not attributes or a library

Attributes (`@test`, `@cases`) exist in the grammar and would work, but a block form keeps the table inside the item and lets the parser type the columns; annotations push data into strings or static arrays. A library-only design (Go) cannot rewrite assertions or derive the matrix. The cost is five keywords (`test`, `expect`, `require`, `fixture`, `scenario`) plus contextual words legal only inside test items.

## 3. Plugging into the project's machinery

### 3.1 Core map and matrix

`tests=` in `// core:` entries becomes derived: a test that calls `vi_push` (statically, from the checked AST; dynamically confirmed by the interpreter's call trace) fills `tests=` with the test path; `tools/core_map.py --check` compares and the hand-written field goes away. Rule rows get a universe: ids from docs/spec/CORE_CALCULUS.md and codes from docs/spec/ERROR_CODES.md, not from test names, so an untested rule is a row of five empty cells. Rule attribution: a `compile_fail` test with code `E1413` fills the row of the rule that docs/spec/ERROR_CODES.md maps to that code; a positive test fills a rule when it is named for it (`test "R-MAT-5 ok: ..."`) or attributed `@rule(R-MAT-5)`. Columns stay as in docs/spec/CORE_MAP_SPEC.md.

Blocking versus reporting, with 103.22 in mind (a gate green because every cell says `none` is hollow): **block** when a commit adds a rule id, an error code or a public std function without a test filling its `unit` cell (delta rule, no excuses); **block** when the empty-cell count grows (a ratchet, published on the board); **report** the absolute count and the worst rows per family. No `none`-with-reason escape for `unit`; `mutation` and `diff` stay informational until the Caiman-level mutation runner exists.

### 3.2 Mutation testing as a standing tool

Today: `mutation_tests.rs` mutates *programs* (near-miss sources that must be rejected, a check of the checker, 155 variants, 154 killed per 96.2) and `tools/std_mutate.py` mutates *std source text* (operator swaps, constant bumps) and runs the std programs in the interpreter. A Caiman-level runner needs: (a) mutation operators in the compiler on the checked AST, `caiman test --mutate <fn>` with operators: flip comparison, bump constant, swap arms, delete arm, **unqualify or rename a variant in a pattern**, drop a `?`, negate a condition; (b) the test impact index (3.4) so each mutant runs only the tests that reach the function; (c) output in `tests/std_mutations.json` shape, with survivors listed and a ratchet. The pattern operator is the one that would have caught 103.29: mutating `Shape::Dot =>` into `Dot =>` must change some test's outcome; today no test notices.

### 3.3 Coverage

The interpreter counts visited nodes at no design cost: `caiman test --coverage` writes per-function line coverage and, more usefully, **arm coverage** (which `match` arms fired, and from which variant) and **row coverage** (which table rows reached which function). Arm coverage is the direct instrument for the trigger bug: an arm that fires for a variant it does not name is reported.

### 3.4 Test impact analysis

The gate takes about ten minutes under load (the broker K/D run is most of it). The runner records, per unit, the set of functions and rules it reached (interpreter trace, one run); a change touching functions F runs the units whose reach set meets F plus every `compile_fail` for a touched rule family. Pre-push runs the affected set; the full set plus seed sweeps runs in the gate and nightly. Risk: the index is stale after a refactor that moves code between functions; the rule is "a unit with no reach record runs always", and the index is rebuilt by the full run.

## 4. v1 subset, cost, ordering, cuts

Ships first (lane 039, "test runner core", one lane): `test` blocks, `expect`/`require` with value capture, case tables with `name` and typed columns, `Outcome` for panics, per-unit process isolation in C, both engines by default, `--seed`, `--filter`, `compile_fail` with caret markers, and the runner as a subcommand of the prototype. Lane 040 ("matrix from tests"): derived `tests=`, the rule universe, the delta and ratchet gate rules, migration of `rule_tests.rs` positive and negative cases to `.cm` tests (mechanical; the Rust files stay until the matrix shows the migrated rows filled). Lane 041: fixtures with `teardown`, scopes, cased fixtures, `scenario`/`step`/`branch`/`checkpoint`, `defer`. Lane 042: property tests with derived generators and shrinking, snapshots with `--accept`. Lane 043: `bench` blocks, arm coverage, mutation operators in the compiler, test impact index. Estimate: five lanes; 039 and 040 are each one Haiku-build Sonnet-validate cycle; 041 and 042 are the risky ones (ownership of fixtures, shrink trees).

Ordering: 039 and 040 before lane 035 (traits): tables need no generics because columns are concrete types, and `Outcome[T]` is a std enum the prototype can special-case the way `Result` is. Lane 039 should land *after* lane 037's E1413 rule (two weeks of tests written against a checker that still accepts bare uppercase names would hide the bug in every table), and the first table written is the Shape table of section 5. Lane 042 needs lane 035 (derived generators are a trait, `Arbitrary[T]`). Lane 041's unique fixtures need lane 038 only for fixtures holding `Result[_, Bytes]`; counted and resource fixtures work before it. The test runner is the S1 self-hosting candidate (91.1): lane 039 is written in Rust inside the prototype; the rewrite in Caiman is the S1 gate item, not part of this plan.

Cut: a mock or spy framework (capability handlers are the seam; fakes are values), a BDD text DSL, pairwise generation, inline snapshots, multi-core scheduling beyond one process per unit (the gate's cost is the broker), contract testing (no second service exists), coverage-guided fuzzing (lane 026's generator stays a tool).

## 5. Acceptance demonstration: eight shapes that catch the catch-all bug

Program under test in every shape: `enum Shape { Circle(Int), Line, Dot }`, `fn area(s: Shape): Int { match s { Shape::Circle(r) => r, Dot => 7 } }` (accepted today; `area(Shape::Line)` is 7).

1. **Per-variant table, every variant a row.** Fails today on row `line` (`expect 7 == 1`, with `s = Shape::Line` printed).
```
test "area by variant" cases {
    | name   | s: Shape        | want: Int |
    | circle | Circle(3)       | 3         |
    | line   | Line            | 1         |
    | dot    | Dot             | 7         |
} { expect area(s) == want; }
```
2. **Compile-fail on an unresolved uppercase name.** Fails today because the program is accepted; passes once E1413 exists.
```
test compile_fail "bare uppercase that is no variant" {
    enum Shape { Circle(Int), Line, Dot }
    fn area(s: Shape): Int { match s { Shape::Circle(r) => r, Dott => 7 } }
    //                                                       ^ E1413
}
```
3. **Compile-fail on a non-exhaustive match after the fix.** Once `Dot` resolves to the variant, the match lacks `Line`; this pins the interaction of R-MAT-5 with R-MAT-2 (E1407).
```
test compile_fail "resolved variant does not act as a wildcard" {
    enum Shape { Circle(Int), Line, Dot }
    fn area(s: Shape): Int { match s { Shape::Circle(r) => r, Dot => 7 } }
    //                       ^ E1407 missing `Line`
}
```
4. **Property against a reference implementation over a derived generator.** Fails today on the first `Line` the generator produces, shrunk to `Line`.
```
fn area_ref(s: Shape): Int { match s { Shape::Circle(r) => r, Shape::Line => 1, Shape::Dot => 7 } }
test "area agrees with the qualified reference" for any (s: Shape) { expect area(s) == area_ref(s); }
```
5. **Arm coverage expectation.** The runner reports that arm 2 fired for `Line`, a variant it does not name.
```
test "each arm fires only for its variant" cases {
    | name | s: Shape |
    | c    | Circle(1) |
    | l    | Line      |
    | d    | Dot       |
} { discard area(s); expect arms_of(area) fired_only_for_named_variants; }
```
(`arms_of` is a runner intrinsic over the coverage record; the least certain shape, kept because it fails *without* knowing the expected numbers.)
6. **Mutation that must be killed.** The operator "unqualify a variant pattern" applied to `area_ref` produces exactly the buggy program; the test set must change outcome. Today the std mutation runner cannot express it; after lane 043: `caiman test --mutate area_ref --operators unqualify` reports the mutant as surviving, which is a red line.
7. **Snapshot of the dispatch.** A table of variant to arm index, reviewed once:
```
test "area dispatch" { expect snapshot(for_each_variant(Shape, area)); }
```
The snapshot reads `Circle(0) -> 0, Line -> 1 (arm `Dot`), Dot -> 1`, and a reviewer sees `Line` landing on the `Dot` arm. Weaker than 1 (needs a human), listed because it is the shape that catches bugs nobody predicted a row for.
8. **Doctest in the guide.** The guide's match example gains output lines, and `guide_check` runs it in both engines:
```
/// match s { Shape::Circle(r) => r, Dot => 7 }
/// area(Shape::Line)   // => 1
```
Shapes 1 and 4 are what authors write; 2 and 3 are what the compiler project writes per rule (the `unit` cells of R-MAT-5 and R-MAT-2); 6 is the standing guard.

## 6. Open questions, risks, DevEx measurement

Open questions. (a) `expect` value capture across effects: re-evaluating sub-expressions for the message is wrong when they have effects; the rewrite binds each sub-expression once (let-insertion), so `expect` operands are evaluated left to right exactly once; say so in the calculus. (b) A body that moves a fixture into a channel leaves `teardown` nothing; the checker knows the parameter is consumed, so `teardown` runs only when the value is still held (about 60 calculus words). (c) Per-unit isolation in the interpreter means a fresh run per row, so suite-scoped fixtures are re-created there; acceptable for v1. (d) Packages: `test` items see package-private names, are excluded from `exposes`, and do not count for the size lint W1501. (e) Multi-line table cells: forbid in v1.


Answers to B-509 (lane 131, DECISIONS 116.131; each is decided, with its reason and the trigger that reopens it):
- (a) `teardown` with a moved fixture: `teardown` runs only when the body still holds the fixture value at its end, because the checker already tracks the move (R-OWN-2) and a consumed value's new owner carries its close obligations (R-OWN-7). Reopen if `--leaks` shows a test leaking a fixture that its consumer could not close (for example one sent on a channel that is then dropped). Not built: `teardown` does not exist yet.
- (b) Suite-scoped fixtures are re-created once per interpreter run and once per C process, which is acceptable for v1: per-unit isolation is what makes `file:line` replay exact (lane 039). Reopen if suite set-up exceeds 20 percent of the runner's wall time on prototype/tests/testing.
- (c) `examples` on `var` and `unique` parameters: a row on a `var` parameter is rejected with the existing E0113, because a cell is a temporary and never a `var` binding (the `each` check reports it in the front end too). A row on a `unique` parameter is accepted, because every row is its own unit that builds its cells fresh. Tested by tests/testing/compile/each_var_param.cm and tests/testing/each/each_unique.cm. Reopen if more than 10 std functions with a `var` parameter can be tested only through `test` blocks.
- (d) `each` and `any` over a Str or Bytes length range are refused in v1: such a cell is E1401 "no generator for type Str". A length range needs a content generator and structural shrinking (DECISIONS 103.38 (4)), and those come with the derived generators after lane 042. Reopen if the owner pulls derived generators into v1.
- (e) Per-unit isolation is the default. Under the simulator (the interpreter's default), each unit runs on a fresh simulated disk. In C, each unit gets its own temporary directory under the runner's temporary root. A future `--real` run (not built) uses the real path the program names and runs the units one at a time. Reopen if a real-path test needs parallel units.

Risks. The ratchet can be gamed by trivial tests (`test "x" { discard f(1); }` fills a `unit` cell); the mutation column is the honest one, so the board reports the empty-cell count next to the kill rate, never alone (103.22 again). Assertion rewriting is compiler code with its own bug surface; snapshot tests of its messages are part of lane 039. The contextual keywords are only valid inside test items, so user code is unaffected. Property derivation depends on lane 035 and slips with it; tables and compile-fail do not, and they are the shapes that catch the trigger bug.

How to measure DevEx (bars set before the run). (1) Blind-author round in the 028/036 format with a testing task: write a table for `parse_int` with at least eight rows, two of them errors, and a scenario over the kv log with two branches; record compile-fix rounds, rows written per minute of transcript, and whether the author reached for `print`-and-diff instead; bar: 4 of 6 authors complete both with at most one fix round. (2) Failure-message rating: take 20 failing tests (mutants of std), show each failure message to three fresh Sonnet readers who must name the bug's location and cause without the source; bar: 15 of 20 located from the message alone, against a `got/want` baseline measured first. (3) Time to table: the lines and tokens to express the std16 `bd_*` programs (144 programs today, each a hand-rolled `t(cond, id)` list) as tables; bar: under 0.6 of today's lines with every check preserved. (4) The matrix: empty `unit` cells for rules go from 236 of 540 to under 60 after lane 040, with the kill rate of `mutation_tests.rs` unchanged. (5) Gate time: the affected-only run on a one-function change finishes under 90 s on the loaded laptop; the full gate stays within its current ten minutes with the migrated tests.
