# TESTING_RUNNER: the test runner core (`caiman-proto test`), first version

Status: current
Area: language testing
Covers: tools/matrix_gen.py, tools/matrix_universe.py, prototype/src/testrun.rs, prototype/src/testlower.rs, prototype/src/parser.rs, prototype/tests/test_runner.rs, prototype/tests/emit_c_identity.rs, tools/test_revert_037.sh, tools/test_seed_diff.sh

Lane 039. Design: `docs/design/TESTING_DESIGN_2.md` (wins over `docs/design/TESTING_DESIGN.md` where they differ), DECISIONS 103.33 (constructs), 103.46 (resource record), 103.47 (selectors). Syntax is provisional. This file is the reference for what is built; the normative rules R-TST-1 to R-TST-3 live here until the calculus word cap (9000, gate line `word_cap`) has room for about 230 words.

## 1. What a user writes

```
test "name" { check a == b; let x = f()?; }        // R-TST-1, R-TST-2
examples f { 3 => 9;  (1, 2) => Err(Empty);  x => is Ok(_);  y => panics "overflow"; }   // R-TST-3
fn g(x: Int): Int = todo;                           // type-checks; stops with "not implemented: g"
```

Compile-fail tests are files under a `compile/` directory: line 1 `// expect: compile E1413`, and optional caret lines `//   ^ E1413 text` under a source line (code, text the message must contain, and the diagnostic's line; the column is not checked because diagnostics carry lines only). A package diagnostic ends `at line N of <file>`, where N is that file's own line: the caret matches it when its source line is N and the file is the checked one.

**R-TST-1 Test items.** `test` and `examples` items exist only under `caiman test` and are absent from every other build (the parser always reads them; every other pass ignores them). They see package-private names. A test's effects are inferred. In a test body `?` is allowed and an `Err` ends the unit as a failure carrying the error; a stop (panic) ends it as a failure. `check` is a statement keyword inside a `test` block only; elsewhere it is an ordinary name.

**R-TST-2 check.** `check e;` requires `e: Bool`. Operands of `==`, `!=`, `<`, `<=`, `>`, `>=`, the scrutinee of `is` and the whole check are bound once (let-insertion), left to right. The arguments of a call among them are bound too, up to 4 levels (the operand is level 1), where the parameter keeps the value readable after the call: a scalar, `Str`, a counted struct or enum, or a `borrow` parameter given a fresh owned value. A value the call moves or changes is not bound (a `Bytes` or `unique` parameter, a `var` one), and the arguments of a builtin or a method call are not walked; once one argument stays inline, the later ones stay inline too. A variable argument is read where it stands: before a later argument that is bound, a variable of a copied type is read into a temporary (not shown), and any other variable (a `Bytes` lent through `borrow`, a moved value) keeps the later arguments inline; a `var` parameter takes the place and is unaffected. `&&` and `||` keep short-circuit order; a false result records a failure, prints each value with its source text in evaluation order and execution continues; the unit fails if any check failed. Examples rows are unchanged.

**R-TST-3 examples.** `examples f { cells => want; }` requires `f` in scope with as many parameters as cells. A bare `UpperIdent` (or `UpperIdent(args)`) in a cell or in `want` resolves against the declared parameter or return type (for `Result[E, T]`, `Ok(x)` against `T` and `Err(x)` against `E`), as R-MAT-5 does for patterns. Each row is a unit named by its file and line (one row per line). It passes iff the call equals `want`, or matches the pattern after `is`, or stops with a message containing the text after `panics` (any stop when no text).

## 2. How a unit runs

`testlower.rs` rewrites the selected units into functions `__unit_K` of one program; its `main` runs the unit named by `arg(0)`. That program goes through the normal front end (checker, types, `is` lowering), so a test is checked like any code. Interpreter: a fresh interpreter per unit (fresh simulated disk, optional `--seed`). C: `cgen::emit_for_runner`, one `cc -O0` build per file (`--sanitize`: `-fsanitize=address,undefined`), then one process per unit in a fresh 0700 temporary directory, `-j N` at a time (default 4), `CAIMAN_STATS=1`. Default engines: both; any difference in verdict or output is the verdict `diff` and a failure of its own.

Resource assertions (lane 144 R4): a test or an `examples` item may carry them in the contiguous `//` comment lines directly above it (no keyword, no syntax change; the runner reads the source text, the lexer drops comments):

```
// expect: allocs<=3 peak<=28
test "buffers" { ... }
```

Words: `allocs<=N` (the counter `allocs`), `bytes<=N` (the counter `bytes_new`: the number of Bytes buffers made), `peak<=N` (`peak_live_bytes`), `live==0` (`live`), `engine c|interp|both` (per-unit engine selector: `engine c` runs on C only and skips the interpreter, `engine interp` runs on the interpreter only, and an unknown engine word is refused). Several words per line, separated by spaces or commas; other `expect:` words are ignored, so `// expect: compile E....` headers are unchanged, and `// expect: leaks` exempts a unit from `--leaks`. An `examples` header applies to each row. Only the C engine measures them: a violated assertion fails the unit on the C engine with a failure entry (`check allocs<=2   (line 1)`, `value = allocs 3 > 2`); the interpreter has no counters, so its JSON record says `"result":"not measured"` and it does not fail on them (the engines are compared before the resource assertions, so this is never a `diff`). The JSON field `expect` lists, per assertion, `assert`, `result` (`pass`, `fail`, `not measured`) and `measured`. A failing assertion is an ordinary failing unit: the run exits 1, the gate fails, and the matrix cells of that unit stay empty (`tools/matrix_gen.py` fills cells from passing units only).

What the counters measure (lane 144 R4): the runner's build starts the counts when the user's program starts (`rt_unit_snapshot`, called from the runtime's `rt_main` after the root task is set up), so `allocs`, `frees`, `live`, `bytes_new`, `peak_live_bytes` are deltas of the test, not of the process. The runtime's own bookkeeping is not counted: its trace buffers (the runner runs with `CAIMAN_TRACE=on`), the result block of the unit's root task and the root task's frame. The consequence: an empty test reports allocs 0, frees 0, live 0, peak 0. The peak is the highest live bytes reached after the start. `bytes_copied`, `bytes_zeroed` and the other fields of the stats line stay whole-process counts (they still include the runtime's startup). The runner-only text is `runner_counters` in `prototype/src/cgen.rs`; the emitted C of other programs is unchanged.

`--leaks` (also profile key `leaks`): a C unit whose `live` delta is not 0 at exit fails with `leak: N allocations still live`, unless its header says `// expect: leaks`. Under 117.329 D2 (`docs/design/TESTING_DESIGN_2.md` section 5.3), an `examples` row expecting `=> panics` is exempt (`not counted: the row expects a panic`) because the trap path frees nothing. Nothing else changes for such a unit.

Unit protocol (lane 144 R3, typed): each report is one call of the internal builtin `__unit(kind, name, status, line, label, value, ...)` (not a user-visible name; the interpreter appends it to `RunOutput.units`, the C build writes it to the file named by `CAIMAN_UNIT_OUT`). Kinds: `check` (a failed check: name = the check source, values = (label, value) pairs), `err` (the test ended on `?`), `todo` (a `fn f(..) = todo;` ran, name = the message), `ret` (an examples row returned). A `Str` value is reported quoted: `"` and `\` and newline, CR, tab are written as `\"`, `\\`, `\n`, `\r`, `\t`; any other value keeps its print form. The C file format is `<len>:<bytes>` per field and one newline per record (`testrun.rs` `encode_unit` / `decode_units`). A stop message (`fails: msg`, a panic) is still a trace line. Unit ids: a unit is `file:line`; when a line holds more than one unit (two `examples` rows written on one line, B-465), each of them is `file:line:index`, the 0-based position of the unit on that line (a line with one unit keeps `file:line`, so existing ids do not change).

## 3. Selectors (103.47)

`caiman-proto test [path[:line]] [name-glob] [options]`. A path is a file or directory (a directory is scanned for files with `test`/`examples` items and, under `compile/`, compile-fail files). `file:line` selects the test whose body contains the line, the row at the line, or all rows of an `examples` block when the line is its header. `path:line:index` selects one unit of a line that holds several (the `:index` of its id). A word that is not an existing path is a name glob (`*`, `?`; a word with no wildcard is a substring match on the test name or row text), except a word that names a file or a directory (its path part, before any `:line` or `:line:index`, ends `.cm` or `/`) and does not exist: that is a usage error (`error: no such path: <word>` and the usage on stderr, exit 2, nothing run).

| option | meaning |
|---|---|
| `--kind test,examples,compile_fail` | kind of unit |
| `--failed` | the last run's failures (`.caiman/failed.txt`; `CAIMAN_STATE_DIR` moves it) |
| `--changed [--since C]` | units in files that reach (through `import`) a file changed since `C` (default HEAD) or untracked; whole files, conservative; call-fact precision is lane 043 |
| `--fast [--budget-ms N]` | skip units whose stored time (`.caiman/times.tsv`) is over the budget (default 1000 ms) |
| `--shard I/N` | the units whose key hashes (FNV-1a) to `I-1` mod `N` |
| `--profile P` | defaults from `caiman-test.toml` section `[profile.P]` (keys `kind`, `engine`, `fast`, `changed`, `since`, `budget_ms`, `jobs`, `seed`, `timeout_ms`); built-ins `smoke` (fast, 200 ms, interpreter), `pre-push` (changed), `full` |
| `--timeout-ms N` | the limit of one unit, default 30000 (profile key `timeout_ms`): a unit that runs longer is verdict `timeout`, a failure; its C process is killed (SIGKILL) and reaped, its interpreter run stops at its next check (every 4096 operations), and the other units still run |
| `--engine interp|c|both`, `--seed N`, `--sanitize`, `-j N`, `--perf` | engines, simulator seed (in the replay line; it also seeds the C side of both engines through `CAIMAN_SEED=N`, and the profile key `seed` does the same; a run without a seed removes `CAIMAN_SEED` from the C children's environment; lane 364, DECISIONS 117.364), ASan+UBSan, parallel C units, `--perf`: the runtime's own instruction and cycle counters (user space, from the first instruction of the user's program to its exit; `CAIMAN_PERF=1`, opened with `perf_event_open`, null when the kernel refuses them; no `perf stat` wrapper) |
| `--wide`, `--json`, `--out FILE`, `--list` | resource columns, JSON lines to stdout, JSON lines to a file, list selected units |
| `--watch` | block on inotify (Linux), rerun on a save; no polling |

Categories are derived, not written: kind, speed (measured, stored), engine, file. `--piece`, `--rule`, `--code` are still refused: lane 040 built the matrix (section 7), and the selectors would read `prototype/tests/test_index.jsonl`; they are the next small step. A hand tag is not built (103.47).

## 4. Result lines (JSON, schema `caiman-test/1`; the interface for lanes 040, 048, bench and the graph)

One line per unit and engine. Names and units are stable; a field the engine cannot measure is `null`.

| field | meaning |
|---|---|
| `unit`, `file`, `line`, `name`, `kind` | the unit id: `file:line`, or `file:line:index` on a line that holds more than one unit; kind `test`, `examples`, `compile_fail` |
| `engine` | `interp`, `c`, `front-end` |
| `verdict` | `pass`, `fail`, `todo`, `error` (did not build or run), `diff` is reported on the text line only: the two engine lines keep their own verdicts |
| `seed`, `reason`, `reached`, `codes` | seed (0 when none), one-line reason for non-check failures, direct callees of the unit (`examples f`: `[f]`), and for `compile_fail` the sorted codes the file asserts (header and carets; lane 040) |
| `agree` | `true` or `false` when both engines ran and neither errored (`false` = the `diff` verdict of the text line), else `null` (lane 040) |
| `failures` | per failed check: `line`, `check` (text), `values` as `[label, value]` pairs |
| `wall_us` | microseconds of the unit (C: process wall time) |
| `allocs`, `frees`, `live` | runtime counts of the test (C only; from the start of the user program, see section 2, resource assertions): `live` = blocks of the test still live at exit |
| `bytes_new`, `peak_live_bytes` | counts and bytes of the test (C only; `bytes_new` = Bytes buffers made, `peak_live_bytes` = highest live bytes reached after the start); `bytes_copied`, `bytes_zeroed` are whole-process |
| `expect` | the resource assertions of the header comment: `assert`, `result` (`pass`, `fail`, `not measured` on the interpreter, `not counted` on `--leaks` for a `=> panics` row), `measured` (section 2, resource assertions) |
| `frames` | frames spawned plus called (C only) |
| `peak_rss_kb` | kilobytes, from `wait4` (C only) |
| `instructions`, `cycles` | with `--perf` (C only); the runtime's counters, null when the kernel refuses them |
| `verdict` | `pass`, `fail`, `todo`, `error`, `diff`, `timeout` (any verdict but `pass` fails the run) |
| `ops` | interpreter operations (interpreter only) |

Text output: failures in full, then `test result: ok|FAILED. N passed; ...`. `--wide` adds one row per unit with wall time, allocs, frees, live, peak live bytes, zeroed bytes, RSS.

## 5. Deviations from docs/design/TESTING_DESIGN_2.md, and what is not built

- No lists, tuples or `any` in the prototype: the "table in a `for`" form of candidate 0 is lane 041; `any` rows are lane 042 (a parse error that says so). A `for i in a..b` loop works, and its variable leads the failure report (`for i = 2`).
- `check` value capture covers the operands of comparisons, `is` scrutinees, the whole check and the call arguments among them, up to 4 levels (R-TST-2). A call inside another expression (an operator, a method call, a builtin's argument) is not shown on its own; its value appears only inside the bound value that contains it. A variable comparison operand is read after the other operand ran (only non-trivial operands are bound), so `check k == bump(k, 0)`, where `bump` changes `k` through a `var` parameter, differs from the expression `k == bump(k, 0)` (B-821; the fix needs the operand's type in the lowering). Nested patterns (`Err(NoUnit)` in `is`) are not in the prototype's patterns; write `Err(_)`.
- `exit` now has type `!` (never) in the checker and the C backend, so `fn f(): T = todo;` type-checks.
- `<name>_test.cm` private access is by an explicit `import` of the subject module (a module of the same package shows all its items), not automatic.
- Trace since the last passing check, sim intrinsics, `--seeds a..b` sweeps: lane 041. `--promote`: lane 042. Reach records and precise `--changed`: lane 043.
- Compile-fail files run the front end once (it is engine independent); the C backend is not asked to reject.
- The per-unit timeout (`--timeout-ms`) is the only limit: a unit is not stopped by anything else. The interpreter check covers ordinary operations; a MIR run (`--run-mir`) is not checked.

## 6. Checks of lane 039

See `lanes/done/039-HANDOFF.md`: C1 isolation and error reporting (`prototype/tests/test_runner.rs`), C2 the shapes with lane 037's rule reverted (`tools/test_revert_037.sh`), C3 converted cases (`prototype/tests/testing/rules`, `.../std`), C4 differential and sanitizer (`tools/test_seed_diff.sh`), C5 the gate.

## 7. The matrix from tests (lane 040)

`tools/matrix_gen.py` writes `docs/generated/MATRIX.md` and gates it (`--check`, gate line `coverage_matrix`). Universe: rule ids from `docs/spec/CORE_CALCULUS.md` (bold ids, ranges expanded, plus the ids only the error-code table names: R-CTX, R-SIZE), codes from `docs/spec/ERROR_CODES.md`, core pieces from `// core:` entries; never from test names (`tools/matrix_universe.py`). The runner's records are reduced to `prototype/tests/test_index.jsonl` (`matrix_gen.py --refresh-index`; the gate regenerates it and fails on a difference, so the committed index cannot be edited by hand).

Cells are filled by passing tests only, and never by a hollow unit (below). Sources: runner units (file stem `mat_5_ok_...`, `R-MAT-5` in a name, or a `// rule: R-MAT-5` tag line), compile_fail units (their `codes` fill `unit` and `compile_fail` of the rules the table maps the code to), Rust test functions named `<family>_<n>_<ok|fail>_...` in `prototype/src/*_tests.rs`, quoted code literals on assertion lines of Rust tests, the differential corpus (a program's `// rule:` tags first, its file name only when it has none), `rule_mutations.json` and `std_mutations.json` for `mutation`, and for core pieces the reach of tests (docs/spec/CORE_MAP_SPEC.md "Derived tests").

Gate. BLOCKING: a rule id, error code or public function that is not in `tools/matrix_baseline.json` and has no unit test; a cell that was filled in the baseline and is empty now (the ratchet, per cell, so filling one cell cannot pay for emptying another). REPORTING: absolute counts per section, per rule family, and the codes the prototype never emits, always printed next to the mutation kill rate. `--update-baseline` refuses to write a baseline that is worse; `--force-raise REASON` leaves the reason in the file. Seeded tests: `tools/test_matrix_gen.py` (a new untested rule fails, a deleted test raises the ratchet).

Gaming risks seen (all unverified beyond the stated shape): a code literal on an assertion line of a Rust test fills the cell without proving that the test rejects the program; core-piece reach is a text-level call graph that over-approximates; a `// rule:` tag is a claim; `asan` and `leak` fill together with the corpus run; a test that only mentions a function in a Rust file counts as reach. The kill rate in the report is of near-miss programs (rules) and operator swaps (std), not of the new `.cm` tests; the `unqualify a variant pattern` operator of `tools/std_mutate.py --op unqualify` is equivalent under the current checker (it means the same since 103.27) and is killed only on a checker that reverts the rule.

Hollow units (lane 147, B-429; DECISIONS 103.22 note). A `test` unit is hollow when every `check` of its body is a constant that holds (`check true;`, `check 1 == 1;`), or it has no check at all (a body of only `discard f(1);` statements), and no resource assertion header (section 2) stands above it. A constant check that is false (`check false;` in a match arm: the arm is not reached) is a real assertion; `examples` rows and `compile_fail` units are never hollow; a unit whose `test` item cannot be found in its file is not hollow. A hollow unit fills no cell (rules and core pieces), and MATRIX.md lists it next to the kill rate (`hollow units: N`). This is reporting only: there is no blocking threshold, and a cell that only a hollow unit filled shows up as an ordinary ratchet item. The rule reads the tokens of the file (`tools/matrix_gen.py`, section "hollow units"; the tokens follow `prototype/src/lexer.rs`), so a check over a name bound to a constant still counts as real. Seeded cases: `tools/test_matrix_gen.py`, classes `Hollow` and `CorpusTags`.

Corpus tags (lane 147, B-178). A program of `prototype/tests/programs` or `prototype/examples` is attributed by its `// rule: R-XXX-n` tags (ids of the universe) first, and by its file name only when it has none (the name fallback stays). A corpus tag goes on the last line of the program, so that no source line moves: the emitted C carries `#line` directives, and the emit-c baseline below stays valid. MATRIX.md states how many corpus rules (and their diff, asan and leak cells) are still attributed by file name only. Lane 147 tagged 88 programs whose names match no rule, each with the rules its own header comment cites.

Emit-c identity baseline (lane 147, B-534). `prototype/tests/emit_c_identity.rs` (gate line `test_emit_c_identity`) re-emits every entry of `prototype/tests/emit_c_baseline.tsv` (every `.cm` file tracked when the file was written, 3018 at lane 147, plus the generated 10 000-line program) and compares the exit status, the stdout length and FNV-1a 64 of stdout and stderr, with repository-relative paths and the root written as `<root>`. A lane that changes the emitted C on purpose regenerates it, from `prototype/`: `CAIMAN_WRITE_EMIT_C_BASELINE=1 cargo test --test emit_c_identity` (it writes the file from `git ls-files`, then checks against it, which also shows that two runs agree). A merge conflict in the file is resolved by regenerating it.
