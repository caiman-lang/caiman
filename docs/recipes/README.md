# Recipes: task-indexed, compiler-verified how-tos

Status: current
Area: recipes
Covers: tools/check_recipes.py, docs/recipes, examples/recipes

A recipe answers one task ("read a file line by line") for a program author or an agent, in a fixed shape: a goal, a program that works, why it is safe, the wrong attempt people make, the compiler's real message for it, and the one-line fix. Nothing in a recipe is typed by hand: the program, its output, the wrong program and the message are quoted from files, and `tools/check_recipes.py` re-runs those files on both engines and compares them with the quotes (the idea of `tools/guide_check.sh`, for tasks instead of features; DECISIONS 117.312 and 117.27 rule 5). The language guide (`docs/spec/LANGUAGE_GUIDE.md`) is ordered by feature; the recipes are ordered by task. This file is the format; the checker implements it, and where the two differ the checker is the bug.

## Recipe file

A recipe is `docs/recipes/NNN-slug.md`: NNN is three digits, the slug is lowercase letters, digits and hyphens. Only files of this form in `docs/recipes` are recipes; this README and the generated `docs/recipes/INDEX.md` are not. The id of a recipe is `NNN-slug`.

The file starts with one title line `# <title>`, then header lines, each `Key: value` on one line, in any order, with blank lines allowed between them and no other text before `## Program`. The keys are the status header of `docs/README.md` section 3 (`Status:`, `Area:`, `Covers:`, all three required) and these; a key twice, or a key not named here, fails:

- `Tags:` a comma-separated list of lowercase words.
- `Goal:` one line, the task in the reader's words.
- `Guide:` section numbers of `docs/spec/LANGUAGE_GUIDE.md`, comma-separated, for example `14` or `3, 14`.
- `Mode:` optional, `run` (default) or `test`.
- `Args:` optional, one line, the program arguments (see Files per recipe).
- `Run:` optional, the entry `.cm` file when it is not `examples/recipes/NNN-slug.cm`. A package recipe names its `app/main.cm` here; the entry is `examples/recipes/NNN-slug.cm` or a `.cm` under `examples/recipes/NNN-slug/`, never both forms for one id.
- `Wrong:` required, the failing `.cm` file.

Then exactly these `## ` sections, in this order: `## Program`, `## Why it is safe`, `## Wrong attempt`, `## Fix`, `## See also`. `## Why it is safe` is 2 to 4 non-empty lines that name the ownership, borrow, `var` or effect facts the program relies on. `## See also` is a list of links to guide sections. A recipe may add no other `## ` section.

## Markers

The markdown holds no program text and no program output typed by hand. Every fenced block, and every marker, belongs to one of the five sections (none before `## Program`). A tilde fence (`~~~`) fails. A block (it opens and closes with a line of exactly three backticks, no info string) directly follows one marker line, with no blank line between them. The marker line is exactly one of these five forms (`path` is a repository-relative path):

```
Source: `path`
Output: `path`
Wrong source: `path`
Message: `path`
Fix diff: `wrong` to `right`
```

- `Source`: the recipe program; the path is the entry (`Run:`, else `examples/recipes/NNN-slug.cm`). Exactly once, in `## Program`.
- `Output`: the stored output; the path is the stem plus `.expected`. Exactly once, in `## Program`, after `Source`.
- `Wrong source`: the failing program; the path equals `Wrong:`. Exactly once, in `## Wrong attempt`.
- `Message`: the stored compiler message; the path is the stem plus `.wrong.expected_err`. Exactly once, in `## Wrong attempt`, after `Wrong source`.
- `Fix diff`: the words `wrong` and `right` stand for the `Wrong source` file and the `Source` file. Exactly once, in `## Fix`.

The stem of a recipe is the entry path without `.cm`.

A block equals its file byte for byte, as `tools/guide_check.sh` does for the guide and `tools/check_tour.sh` does for `docs/TOUR.md` (B-075): the lines between the fences, each followed by a newline, are the file text, to which one final newline is added when the file lacks one. A file that holds a line starting with three backticks cannot be quoted and fails. The Fix diff block equals `"".join(difflib.unified_diff(wrong_lines, right_lines, "wrong", "right"))`, where the two line lists are the `Wrong source` file and the `Source` file split with `splitlines(keepends=True)` (default three lines of context), and it has at most 8 changed lines (lines that start with `+` or `-`, not counting the two header lines `--- wrong` and `+++ right`). Two identical files give an empty diff and fail. A fenced block without a marker, a marker without a block, a marker in the wrong section, a repeated marker and a missing marker each fail.

## Files per recipe

A single-file recipe has, in `examples/recipes`:

- `NNN-slug.cm`: the program.
- `NNN-slug.expected`: its output, byte for byte.
- `NNN-slug.wrong.cm`: the same program with the one mistake.
- `NNN-slug.wrong.expected_err`: the compiler's message for it, after masking.
- `NNN-slug.args`: optional, one line of program arguments, in the convention of `examples/guide/NN_name.args` (whitespace-separated; an argument that names a file of the repository is passed as an absolute path). When the file exists, the recipe has an `Args:` line equal to its first line; when it does not, the recipe has no `Args:` line.

A package recipe is a directory `examples/recipes/NNN-slug/`; the entry is the file named by `Run:`, and its siblings (same directory, entry stem) are `<stem>.expected`, `<stem>.wrong.cm` and `<stem>.wrong.expected_err`. Every other file under that directory belongs to the package and is not checked by name.

No other file may sit in `examples/recipes`: a file or directory whose `NNN-slug` has no `docs/recipes/NNN-slug.md`, and a file beside a single-file recipe that is not one of the five above, is an orphan and fails.

## Modes

`Mode: run` (default). The program runs on the interpreter and with `--run-c`, each as one process (no shell, 120 s limit), with `CAIMAN_TRACE` unset, the program path given as an absolute path under the repository root and the working directory `scratch/recipes_check/NNN` (git-ignored, created fresh), so a file the program writes lands there and not in the repository. Both runs must exit 0 and write to stdout exactly the `.expected` file. The interpreter has a simulated disk that sees only files the program wrote itself, so a recipe that reads a file writes it first. The wrong program runs the same way and must exit non-zero on both engines with the same stdout followed by stderr on both; that text, masked, equals `.wrong.expected_err`.

`Mode: test`. `caiman-proto test FILE` runs the file once (it runs both engines itself). It must exit 0 with stdout equal to `.expected` after masking; the wrong program must exit non-zero with stdout followed by stderr equal to `.wrong.expected_err` after masking.

## Masking

Three substitutions only, applied on both sides before any comparison, and already present in the stored files (the third, `<n>`, only in stored and compared text, see Checker): the absolute path of the repository root becomes `<root>`, and on a line that starts with `test result:` the last figure of the form `1.23s` (the seconds at the end of the line) becomes `<time>`. Nothing else is masked: a message that holds another run-dependent value cannot be a recipe message.

## Checker

`python3 tools/check_recipes.py` takes these actions (the first is the default):

- `--check`: checks every recipe and prints `ok NNN-slug` or `FAIL NNN-slug: <reason>` per recipe, then `N recipes`; exit 1 on any failure. It also fails when a recipe or `docs/recipes/INDEX.md` has no `DOCS_MAP.md` row, when `INDEX.md` differs from what `--write` would write, and on an orphan. `--no-run` keeps the text checks and skips the engines.
- `--write`: writes `docs/recipes/INDEX.md` (id, title, goal, tags, link), sorted by id.
- `--self-test`: builds a temporary tree with one tiny good recipe, proves it passes, then breaks it in seeded ways, one at a time, and prints `seeded fail ok: <name>` for each break that `--check` reports with the expected reason. A checker that cannot fail would pass every recipe; this is the proof that it can.
- `--root DIR` checks another tree; `--bin PATH` names the compiler (default `prototype/target/release/caiman-proto` under the root, built with `cargo build --release` in `prototype/` when missing).

The checker applies three masks, on both sides of every message comparison (the stored `.wrong.expected_err` against the real message, and the `Message:` block against its file): the two of `## Masking`, and a third one for the count of a package-size warning. A line that starts with `warning[W1505]:`, `warning[W1504]:` or `warning[W1503]:` and holds a package count (`top-level items`, `depends on`, `is depended on by`) keeps its code and the rest of its text, and only that integer becomes `<n>`, because the count moves whenever a package changes and a stored message would otherwise go stale. The mask hides a number, never a line: a warning line that one side has and the other lacks still fails. `--self-test` proves both directions.

A stale stored message or output is fixed by running the program again and storing what the compiler printed (after masking), never by editing the file by hand. Then `--write` and `--check`.

## Layout

- Files: `examples/recipes/NNN-slug.cm`, `.expected`, `.wrong.cm`, `.wrong.expected_err` and the optional `.args`, or the package directory `examples/recipes/NNN-slug/` (see Files per recipe).
- Numbering starts at 001 and rises by one for each new recipe; an id is never reused, so a gap is a deleted recipe. A reviewer checks this; the checker does not.
- A recipe uses only what `docs/spec/LANGUAGE_GUIDE.md` and `std/*.cm` support today: no feature that is only planned, and no figure without its provenance (compiler commit, flags, host).
- `tools/guide_check.sh` runs only `examples/guide/*.cm` and the `pkg_demo` (its glob is at line 43), so `examples/recipes` is run by `tools/check_recipes.py` alone, and the guide does not quote it.
- The checker works in `scratch/` (`scratch/recipes_check/NNN`), which `.gitignore` excludes; nothing a recipe program writes lands in the repository.

## Gate wiring

`tools/gate.sh` is protected (`tools/protected_paths.txt` has the line `tools/gate*.sh`), so a lane that adds a recipe batch cannot edit it. The orchestrator inserts these two lines directly after the line `run guide_examples bash tools/guide_check.sh` (line 154 of `tools/gate.sh` at base cc8411c4):

```
run recipes_selftest python3 tools/check_recipes.py --self-test
run recipes_check python3 tools/check_recipes.py --check
```

Three facts for that insertion. Once `tools/gate.sh` runs `tools/check_recipes.py`, the file is in the gate closure, so a later change to it needs `merge_check.py --allow tools/check_recipes.py`. Both steps need the release binary; the `guide_examples` step before them builds it, and the checker builds it itself when it is missing. The cost is two compiles per recipe (interpreter and `--run-c`, about 1 s each, unverified). The self-test, with no recipe in the repository, took 11 s on the loaded laptop (observed once).
