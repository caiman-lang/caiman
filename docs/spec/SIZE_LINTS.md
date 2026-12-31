# Size and complexity guards (lane 047)

Status: current
Area: spec
Covers: prototype/src/lint_size.rs, prototype/src/lint_cli.rs, prototype/src/pkg.rs, caiman-lint.toml

Implements DECISIONS 103.35 and 103.42. The limits are **compiler configuration**, checked in the package pass (`pkg.rs`), not a separate tool and not syntax: no new keyword (103.32). They exist only for packages that have a `caiman.toml`; the default package `main` (layers 0 to 3 of the learning path) is never checked and never sees these messages.

## What is measured (counting rules)

Everything is counted on tokens, so a line is a **code line** when it holds at least one token. Blank lines, `//` comments and doc comments (`///`) never count. A multi-line string literal counts as one line (the line of its first character).

| Rule (name in `allow:`) | Metric | Default limit (default level: warn, except `too_complex`: allow) | Code |
|---|---|---|---|
| `too_long` | code lines of a function, signature to closing brace | 60 | W1601 / E1601 |
| `too_deep` | deepest nesting of `if`, `match`, `for`, `while` blocks (`else` is the same level as its `if`; a struct literal or a plain block adds none; the function body is level 0) | 4 | W1602 / E1602 |
| `too_many_params` | parameters (commas at paren depth 1 and bracket depth 0, so `Map[K, V]` is one) | 6 | W1603 / E1603 |
| `too_complex` | cognitive complexity (below); **off by default** (lane 175, B-616, DECISIONS 103.74 item 3): on with `max_cognitive_level = "warn"` (or `level = "warn"`), denied under `strict = true` | 15 | W1604 / E1604 |
| `file_too_long` | code lines of a file | 500 | W1605 / E1605 |
| `test_file_too_long` | code lines of a `*_test.cm` file (its own count and level) | 1000 | W1605 / E1605 |
| `examples_long` | code lines of one `examples` block, header and brace included | 20 | H1607 (hint only) |

**Not counted toward any cap:** `examples` blocks, `test` blocks (top level), comments, blank lines, and generated files (a `// @generated` comment in the first three lines: the file counts 0). These blocks are skipped by name at the top level (`examples <name> {` and `test "<name>" {`), ready for lane 039; until the parser knows them they only matter to this module.

### Cognitive complexity (Sonar style, on tokens)
Start at 0 for a function; nesting level N = the number of enclosing `if`/`else`/`match`/`for`/`while` blocks.
- `if` that does not follow `else`: +1 + N. `match`, `for`, `while`: +1 + N (a `match` is one increment, not one per arm).
- `else` (also in `else if`): +1, no nesting penalty; the `if` after an `else` adds nothing extra.
- `&&` / `||`: +1 for each run of the same operator inside one statement or block (`a && b && c` is +1, `a && b || c` is +2).
- A call to the function itself: +1, once per function.
- No increment for `break`, `continue`, `return`, `?` or early exits. There are no closures yet; when lane 035 adds them they count as nesting.

## Configuration

`caiman-lint.toml` (project, found upward from the entry file) and the package manifest `caiman.toml` (per package, wins) take the same keys. In the manifest they go under a `[limits]` section (the lint file accepts the section or flat keys):

```
[limits]
max_fn_lines = 80              # a limit: max_fn_lines, max_nesting, max_params, max_cognitive,
                               #   max_file_lines, max_test_file_lines, max_examples_lines
max_fn_lines_level = "deny"    # its level: "allow" | "warn" | "deny"   (<key>_level)
level = "warn"                 # one level for all size limits
strict = true                  # deny every size and complexity limit of the package
```

The manifest (not the lint file) also takes `max_exposed` under `[limits]` (lane 340, DECISIONS 117.340 D6): the W1501 limit of that package, a positive whole number, in place of the project `max_exposed` of `caiman-lint.toml`. `std/caiman.toml` sets it to 1000 for the flat kernel (docs/spec/PACKAGES.md).

Order of precedence: built-in defaults, then `caiman-lint.toml`, then the package manifest. Unknown keys and bad values are errors when the file is read.

- **Levels.** `allow` turns the limit off, `warn` prints a warning (the default of every rule except `too_complex`, because size does not make a program wrong), `deny` is a hard compile error (E160x). `too_complex` defaults to `allow` (lane 175): without `strict`, `level` or `max_cognitive_level` a package gets no 1604 diagnostic. A function at exactly the limit never fires when the rule is on.
- **`strict = true`** denies all size and complexity limits of that package, `too_complex` included (the examples hint stays a hint).
- **Release and CI builds** force `deny` on every limit that is not `allow`: pass `--lint-deny` right after the mode flag (`caiman-proto --run-c --lint-deny prog.cm`) or set `CAIMAN_LINT=deny`. An explicit `allow` stays off, so the default-off `too_complex` stays off; the examples hint is never an error.
- **`--lint-report`** measures cognitive complexity whatever the level (it lifts a default or explicit `allow` of `too_complex` to `warn` for the report only), so the calibration of the limit can be re-run while the rule is off.

## The exception form

```
// allow: too_long reason="one table; splitting it would hide the cases"
fn big(...) { ... }
```
- A comment, so no syntax (the `// core:` precedent; the prototype has no attribute form). The rule name is one of the names above; the **reason is mandatory**.
- A function rule (or `examples_long`) attaches to the next item when only comment lines lie between (`///` docs and `// core:` lines may sit in between; a blank line breaks it). A file rule (`file_too_long`, `test_file_too_long`) applies to its whole file wherever it stands (put it under the header comment).
- No reason, an empty reason, or an unknown rule: **error E1606**, and the directive allows nothing. A directive that attaches to nothing: warning W1609.
- An allowed violation is silent, even under `deny`, and is listed by `caiman-proto --lint-report` (`allowed: <rule> <item> ... reason: ...`).

## The baseline (ratchet)

`caiman-lint-baseline.toml` (committed, found upward from the entry file) records violations that already exist, as `"<rule>:<path relative to the file>:<item>" = <value>`. A violation in the baseline with a value no larger than recorded is tolerated silently; a new one, or one that grew, is reported at its level (an error under `deny`/`strict`). Entries that were fixed or improved give warning W1608. An entry of a rule that is off for the package that owns its file (the cognitive rule is off by default) is neither reported nor dropped by `update`, so a baseline written while the rule was on is still there when it is turned on again (lane 433, B-940). The file can only shrink:
- `caiman-proto --lint-baseline init <file.cm>` writes it from the current violations (refuses to overwrite without `--force`: that is the deliberate regeneration).
- `caiman-proto --lint-baseline update <file.cm>` removes fixed entries and lowers improved ones; it **refuses** (exit 1, lists them) if any violation is new or larger than recorded.

## Reports and calibration

`caiman-proto --lint-report [--all] [--dist] [--list] <file.cm>...`: per package the counts per rule and the top offenders, the exceptions with their reasons, the baselined count. `--all` also measures the default package (calibration), `--dist` prints the percentiles and the share of functions that pass all four function limits, `--list` prints every offender. The numbers behind the defaults are in `docs/measurements/SIZE_CALIBRATION.md`.

## Codes

W/E1601 to W/E1605 as in the table (warning or error by level), E1606 bad `allow` directive, H1607 examples hint, W1608 baseline entry can shrink, W1609 `allow` attaches to nothing. Each message names the number, the limit and what to split.

## Goodhart risk
A count invites splitting a function into pieces that are only there to satisfy the number. The guard therefore measures five things instead of one, excludes examples and tests (so a file is not pushed over a cap by its own tests), asks for a reason in writing instead of a silent ignore, and the baseline stops a quiet increase. The doctrine's child test and the review remain the judge of whether a split made the code clearer; see docs/measurements/SIZE_CALIBRATION.md for the splits seen in our own code.
