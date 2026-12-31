# The `caiman` one-tool front end and the formatter

Status: current
Area: tooling
Covers: prototype/src/main.rs, prototype/src/lint_cli.rs, prototype/src/testrun.rs, prototype/src/benchrun.rs, prototype/src/lexer.rs

Date 2026-10-21, lane 173 (B-457; docs only, no code). Decided by DECISIONS 116.173. Facts were checked on main 64a9df04 by reading and grep. Prior art comes from memory and is unverified (labelled).

**The short answer.** A second binary, `caiman`, with nine commands. Each command is a thin mapping onto the dispatch that `caiman-proto` already has. `caiman-proto` and all its flags stay as they are, because the gate, the tools and the benches call them. Two things are new code. One is `caiman check`, which runs the front end only. The other is `caiman fmt`, a layout-only formatter that never adds or removes a line break, keeps comments verbatim, and passes an idempotence and token-equality test over the whole corpus. Everything else is a rename of an existing flag.

## 1. What exists (verified on 64a9df04)

- One crate with one binary: prototype/Cargo.toml names `caiman-proto` and has no `[lib]` or `[[bin]]` section. The dispatch lives in prototype/src/main.rs, lines 760 to 830.
- Subcommands: `test` (main.rs 762, `testrun::main`) and `bench` (765, `benchrun::main`).
- Mode flags (first argument): `--lint-report`, `--lint-baseline`, `--emit-contexts`, `--emit-c`, `--emit-allocs`, `--emit-c-split`, `--emit-mono-stats`, `--emit-mir`, `--run-mir`, `--mir-stats`, `--run-c`, `--time-front` (hidden). Without a mode flag the program runs in the interpreter, and `--seed`, `--loss`, `--max-delay`, `--max-skew` and `--torn` select the seeded simulator.
- Modifier flags: `--diagnostics=json`, `--lint-deny`, `--no-restrict`, `--no-line`, `--no-overflow-checks`, `--no-bounds-checks`, `--no-checks` (an unchecked build, labelled "for measurement only"), and the dump options `--json`, `--dot`, `--alloc-profile`, `--chunk-fns`, `--out-dir`.
- There is no front-end-only check mode and no formatter (grep in prototype/src). The lexer drops comments: `Token` is `{ tok, line }` with no column and no comment token (lexer.rs 60). Comments therefore need their own scan.
- Corpus: 2,948 tracked `.cm` files. None contains a tab, 2 have trailing spaces, and about 2 have an indent that is not a multiple of 4 (a grep and awk probe, rough). Only 441 lines of std/ and broker/ are longer than 100 columns. The corpus is already close to the layout below.
- COMPILER_ARCH plans a "formatter MVP" in step A6 (gate: "corpus reparsed and reformatted idempotently"). Its section 7 makes a formatter written in Caiman the first dogfood target after A7.

## 2. The command set, version 1

| Command | What it does | Wraps (version 1) | New code |
|---|---|---|---|
| `caiman run <file> [args]` | run in the interpreter; `--c` builds through C and runs | default mode; `--run-c` | none |
| `caiman sim --seed N [--loss P ...] <file>` | the seeded simulator, with the replay line | the `--seed` flags of the default mode | none |
| `caiman check <file>` | front end only, diagnostics, exit 0, 1 or 2 | `read_source` plus `front_end`, no run | small: a mode that stops after `front_end` |
| `caiman build <file> [-o out.c]` | emit C (a native binary waits for the build driver of COMPILER_ARCH A5) | `--emit-c` | none |
| `caiman test [paths]` | the test runner | `caiman-proto test` | none |
| `caiman bench [paths]` | the benchmark runner | `caiman-proto bench` | none |
| `caiman fmt [--check] <paths>` | the layout formatter, section 3 | none | the formatter |
| `caiman doc <file>` | every exposed function with its doc comment and its `examples` rows (B-508, lane 175) | none | lane 175 |
| `caiman report <kind> [--json] <file>` | `contexts`, `allocs`, `lint`, `mono`, `arch`, `facts`, `memory` | `--emit-contexts`, `--emit-allocs`, `--lint-report`, `--emit-mono-stats`; `arch`, `facts`, `memory` come with lane 174 and the B-502 lane (docs/design/ARCHITECTURE_RULES_DESIGN.md section 7) | lane 174 |

Shared options are `--diagnostics=json` on every command and `--lint-deny` on `check`, `build` and `run`. `caiman lint baseline init|update` maps onto `--lint-baseline`. These stay on `caiman-proto` only, as developer tools: `--emit-mir`, `--run-mir`, `--mir-stats`, `--time-front`, `--emit-c-split` and the `--no-*-checks` flags. An unchecked build never gets a `caiman` spelling. Later, and not in version 1: `caiman new --pattern <name>` (templates, B-492 sub-lane D) and `caiman test --watch` (103.33).

**Form.** `caiman` is a second `[[bin]]` of the prototype crate. Its `main` turns `caiman <command> ...` into the argument vector that `caiman-proto` already parses and calls the same functions in the same process, so the two cannot drift. COMPILER_ARCH A1 later splits main.rs into a CLI crate and a library; the mapping then moves with it unchanged. Exit codes stay those of today: 0 for success, 1 for diagnostics, 2 for usage or I/O errors. `caiman` alone, or `caiman help`, prints the nine commands. No configuration file is added: `caiman.toml` and `caiman-lint.toml` stay the only ones. These are command words of a tool, not language words, so they do not touch the keyword budget.

**Test of the front end.** Every row above that wraps a flag runs both spellings on the same programs, and the stdout, stderr and exit code must be byte-identical. A test lists the `caiman-proto` modes and fails when one has no `caiman` row and is not on the developer-only list, so a new flag cannot be forgotten.

## 3. The formatter

**Scope (MVP, fixed).** Whitespace inside a line, and nothing else:
1. Indentation: 4 spaces per open `{`, `(` or `[` that is still open at the start of the line. A line that starts with a closer is outdented once. Tabs become spaces.
2. No trailing whitespace. Exactly one final newline, so blank lines at the very end of the file are dropped. Every other blank line stays, because it is a line break, and a blank line also detaches a `// allow:` directive (docs/spec/SIZE_LINTS.md).
3. Spacing: one space after `,` and after `:` in a parameter, field or type annotation; one space on each side of binary operators, `=`, `=>` and `->`; none inside parentheses or brackets, and none before `,`, `;` or `.`; `{` keeps one space before it on its header line.
4. Comments are kept byte for byte and only re-indented when they start a line. The same holds for string and byte literals and for `include "...";` lines (the include preprocessor matches the trimmed text: main.rs `expand_includes`).

**Never, in the MVP:** add or remove a line break, wrap at a width, reorder items or imports, change a token, or touch a file that does not lex. A file that does not lex is left unchanged with exit 1 and the lexer's message. Because line breaks never move, every diagnostic line number stays valid after formatting.

**How it works.** It is a second, trivia-keeping scan in lexer.rs (`lex_layout`): tokens plus the comments and blank lines between them, with columns. It does not use the AST. This amends the DECISIONS 41.6 formatter clause ("the formatter works from the AST with trivia") for the MVP only, because the AST has no spans or comments before COMPILER_ARCH A1; the AST-with-trivia formatter of 41.6 stays the target after A1. That needs no spans in the AST, which COMPILER_ARCH A1 has not added yet, and no parser change. The layout follows from the token sequence and a bracket-depth counter.

**Idempotence and safety test (the formatter's gate):** for every tracked `.cm` file that lexes,
- (a) `fmt(fmt(x)) == fmt(x)` byte for byte;
- (b) `lexer::lex(fmt(x)) == lexer::lex(x)`, tokens and line numbers both. `parser::parse` reads only the tokens (parser.rs 456 to 459), so this equality means the program is the same program. The passes that read raw text, the size lints and the `// allow:` and `// core:` directives, see the same comments on the same lines;
- (c) `caiman fmt --check` exits 0 on `fmt(x)` and 1 on any `x != fmt(x)`;
- (d) no panic on the parser fuzz inputs (COMPILER_ARCH A6: 10^5).

The test runs in the gate over the 2,948 files. The first run commits the formatted corpus as its own commit, with no other change, so that later diffs stay readable.

**Later.** Width-based wrapping and comment alignment come only after A1 (spans) and the A6 recoverable parser. A formatter written in Caiman is the dogfood target of COMPILER_ARCH section 7, after A7. It must produce output byte-identical to the Rust one on the whole corpus, which gives a differential test for free.

## 4. Alternatives refused

- **A shell or Python wrapper named `caiman`.** Refused: host W runs Windows (lanes/COMMON.md 10), and a wrapper parses the arguments a second time.
- **Renaming `caiman-proto` to `caiman`.** Refused: tools/gate.sh, tools/graph.py, the bench scripts and the lane files call `caiman-proto` with its flags.
- **A formatter over the AST.** Refused for the MVP: the AST has no comments and only line numbers. It would need A1 spans and a comment side table first.
- **A width-wrapping pretty printer in the MVP.** Refused: it moves line breaks, and so it moves diagnostic lines and the `file:line` replay ids of 103.33. Idempotence across wraps is also the hard part of every pretty printer (memory, unverified: rustfmt and prettier have long issue histories on it).
- **Writing the formatter in Caiman first.** Refused: it needs the data model of A7, and the tool would wait on the language.

Prior art (memory, unverified): `go` (one tool: `build`, `run`, `test`, `fmt`, `doc`, `vet`) and `cargo` plus `rustfmt` are the one-tool shape this copies. gofmt's rule of "no options" is the model for having no formatter configuration in version 1.

## 5. Reversal triggers and the build lane

- If the command table needs a tenth command before version 1 ships, or a `caiman` row cannot be a pure mapping (state shared across commands), review the second-binary choice against a CLI crate first (A1).
- If the token-equality test (b) fails on a corpus file after a fix, or the formatter needs to move a line break to satisfy a rule, drop that rule from the MVP rather than relax the test.
- The build lane is not scheduled. It is one lane of size M after lanes 174 and 175 (they add `report arch` and `doc`): Haiku builds, Sonnet validates. Its blocking checks are the byte-identical mapping test, the four formatter tests on the corpus, and zero new error codes or language words.
