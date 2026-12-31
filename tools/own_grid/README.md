# tools/own_grid: the ownership-shape grid (lane 575)

Status: current
Area: testing tools
Covers: tools/own_grid

Python 3 standard library only. The tool builds nothing: it takes two release binaries (the base and the head, each with its own std root) and gcc, runs the same cells through both, and classifies what changed by fixed rules, so a regression of what an engine frees or refuses is found without a model. It never runs git, never edits a repository file and writes only under its output directory (default `scratch/own_grid/<run id>/`, git-ignored). Design: `lanes/queue/575-data/grid/study.md.txt` (data) and the goal file of lane 575; decisions D1 to D7 are in DECISIONS note 117.575.

A **cell** is (owner, delivery, payload, binding, wrapper, consumer, context); its program is the declarations it needs and one statement in a counted loop (`let n = 5;`). Grammar G1 has 5,299 cells in tiers S to F (the study's) and tier T, the checker grid of the temporary-lifetime study (D6). A **class key** is owner | delivery family | wrapper family | consumer kind (rule A3).

| file | role |
|---|---|
| `grammar.py`, `gen.py`, `manifests/G1.tsv` | the grammar as data, the program writer (`gen.py --check` compares every cell with the released manifest), the batch programs of at most 50 cells |
| `forms.py` | the completeness table against the kinds of `prototype/src/parser.rs` (`forms.py --check`) |
| `classify.py` | rules R1 to R9 as pure functions (no I/O), the adapters from the runner's raw records and from the T60 review's records |
| `run.py` | the runner and its sub-commands `rounds` and `probe` |
| `stub.py` | the stub compiler, gcc and built program of the tests (scripted per cell id) |
| `test_own_grid.py` | unit tests: `python3 tools/own_grid/test_own_grid.py` (about 100 s, no build needed) |
| `seeds/` | the verbatim programs of the T60 reviews (`*.cm.txt`) and `seeds.tsv` (file, source review, twin cell id or `none`; the 208 programs of `lanes/queue/574-probes/` are listed by path) |

## How to run

Wrap every run in one scope (no `ulimit -v`, it breaks AddressSanitizer):

```
nice -n 10 systemd-run --user --scope -q -p MemoryMax=4G -p MemorySwapMax=0 \
  python3 tools/own_grid/run.py --base-bin B --head-bin H [--base-std DIR] [--head-std DIR] [--profile fast|full|check]
    [--slice EXPR] [--cells N] [--jobs N] [--changed PATH ...] [--expect CLASS:SLICE ...] [--class-slice EXPR]
    [--round-log FILE --round N] [--head-src DIR] [--no-seeds] [--seeds-tsv FILE] [--cc gcc] [--grammar G1] [--out DIR]
python3 tools/own_grid/run.py rounds FILE
python3 tools/own_grid/run.py probe --base-bin B --head-bin H [--base-std DIR] [--head-std DIR] [--round-log FILE --round N] FILE.cm ...
```

Binaries take their std root from `CAIMAN_STD_ROOT` (the `std/` directory itself): pass `--base-std` and `--head-std` for a replay binary built from another commit. The sha256 of each binary is printed. With `--head-src DIR` the tool exits 2 when the head binary is older than the newest file under `DIR/prototype/src`, and a round record carries a sha256 over `DIR/prototype/src` and `DIR/runtime`.

**A slice** is `axis=value,value` terms joined by `&`, `!=` to exclude: `owner=N&wrap!=none&ckind=drop,len,read,tag`. Axes: tier, owner, deliv, pay, bind, wrap, cons, ckind, ctx, and `id~REGEX`.

## Profiles and budgets

- `fast`: the affected cells in the order of rule A3 (affected tier-S cells by id; then round-robin over the class keys, inside a key by sha256 of the id, over tiers A to F; then tier T the same way), the first 400 (`--cells N` changes it). A number of cells, never a time: load changes how long it takes, not which cells run.
- `full`: all affected cells, and the seeds (`seeds.tsv`; with `--slice` only the seeds whose twin cell is in the slice; `--no-seeds` turns them off). A seed whose emitted C is the same on both sides is not run.
- `check`: the verdict leg only, the interpreter at count a on both sides for every cell of the version or the slice, no emit, no gcc. R1 and R2 classify; a cell the base refuses and the head accepts (R3) goes through the whole oracle on the head alone (HEAD-ONLY when it leaks, NEW-ACCEPT when right); every other cell is OK.
- `--class-slice K`: every cell of K inside the run's universe runs, affected or not, and does not count against the budget.
- `--changed PATH ...` trims the artifacts compared (the table of study 5.5); without it everything is compared, which is always sound.

**Selection.** Per cell and side one interpreter run of the single-cell program at count 200 gives the checker verdict and the reference at a; then the MIR executor run (`CAIMAN_MIR_OPT=0`), `--emit-c`, `--emit-c --from-mir` and `--emit-mir` (stdout), hashed after the side's std root and the work directory are replaced by placeholders. Both sides read the same program file, because the emitted C carries `#line` directives with the program path. A cell is affected when a verdict or an artifact hash differs, or the refusal forms differ. About 0.04 CPU-s a cell and side (5 children).

**Oracle O1** (fixed commands): the reference at 200 and 400 on single-cell programs; the MIR executor with `CAIMAN_MIR_OPT=0` at 200 and `=1` at 400 against the reference at the same count (exit 2 `not lowered to MIR yet` and exit 3 are refusals); the AST C on batch programs of at most 50 cells, grouped by owner with flow-context cells apart, built twice (G: `gcc -O0 -DRT_FRAME_POISON`, F: `gcc -O2`, both with `-fsanitize=address,undefined -fno-sanitize-recover=all -Wall -Werror`), each cell run alone at a and b with `ASAN_OPTIONS=detect_leaks=1 CAIMAN_STATS=1`, live counts from F only; the MIR C only for the cells whose MIR C text differs, standalone with literal counts. A side's batch holds only the cells that side emits alone. A `-Wall -Werror` failure is mapped to the cell named by its source line, the batch is rebuilt without the two flags for the run-time verdicts, and the named cells are built alone for their WERR verdict (an error without a cell line names every cell of the batch). Limits: RLIMIT_CPU 60 s per compiler call, 600 s per gcc, 60 s per program (a limit reached is a verdict); a wall backstop of 20 minutes per child (`OWN_GRID_WALL_S` overrides it, for tests) gives no verdict (R8).

**Confirmation.** Two blocking cells per class key (at most 24) and 12 cells drawn in a fixed order from the rest are run again standalone on both sides (the count read from `arg(0)`, one emit, builds G and F, four runs). The standalone verdict is the reported one; a run-time disagreement (exit, stdout, report kind, live count) prints `BATCH-DISAGREES <id> <side> <detail>` and the exit status is 3. About 13 CPU-s a cell at load 20 to 30 (two builds a side).

## The classes (rules R1 to R9, no judgement)

Per side: `chk` (the first `error[Ennnn]`), `ref` (the reference at a and b), and per engine group (`mir`, `astc`, `mirc`) `refuse`, `err` (the worst of MEM > OUT > CC > WERR: MEM a sanitizer report or a death by signal; OUT a differing exit or stdout, a CPU limit, or a live count that falls from a to b; CC a gcc failure without `-Werror`) and `live` (live at a, live at b; growth g = b - a). A side is right on a group when it has no refusal, no error and g = 0.

| rule | condition | class |
|---|---|---|
| R1 | both refused by the checker | REFUSED |
| R2 | base accepts, head refuses | **NEW-REFUSAL** |
| R3 | base refuses, head accepts | each head group judged alone: **HEAD-ONLY** or NEW-ACCEPT |
| R4 | both accept, the reference differs | **REF-CHANGED** |
| R5 | an engine refuses: both ENG-REFUSED; head only and base right **ENG-NEW-REFUSAL**, base not right HEAD-FIX(refuses); base only: head not right **HEAD-ONLY**, right HEAD-FIX(emits) | |
| R6 | `err` on the head only **HEAD-ONLY**; on both, MEM on the head and not on the base **HEAD-WORSE**, else BASE-KEPT; on the base only HEAD-FIX (head g = 0) or HEAD-FIX(part) | |
| R7 | no `err`: growth compared first, then the count at b: head larger **HEAD-ONLY**; smaller HEAD-FIX (g = 0) or BASE-KEPT; equal OK (g = 0) or BASE-KEPT | |
| R8 | a run with no verdict | INFRA: run again alone at the end; still INFRA, exit 3 |
| R9 | the cell's class | the first of its groups in the order HEAD-ONLY, HEAD-WORSE, NEW-REFUSAL, REF-CHANGED, ENG-NEW-REFUSAL, INFRA, BASE-KEPT, HEAD-FIX(part), HEAD-FIX(refuses), HEAD-FIX(emits), HEAD-FIX, NEW-ACCEPT, ENG-REFUSED, OK, REFUSED |

The classes in bold are **blocking**. `--expect CLASS:SLICE` (repeatable) is the only way to excuse a blocking cell: it is printed as `EXPECTED` and does not count; a goal that uses it fixes the slice before its lane starts. A seed is a cell of the run (`seed:<file>`) and counts like one.

## Exit status

0: no blocking cell and every selected cell has a verdict. 1: blocking cells. 2: usage, a missing binary or std root, a stale head binary, `--jobs` above 6. 3: incomplete (an INFRA cell left, or a BATCH-DISAGREES); 3 wins over 1. `--jobs` defaults to 4. A run of 400 cells costs about 600 CPU-s in batches plus the selection and the confirmation; the CPU seconds are summed from `wait4` per child and printed in `CPU-S`.

## Outputs (under `--out`)

- `results.jsonl`: one record per cell (or seed) and side: binary sha256, the selection hashes, checker code, the reference at a and b, each leg's runs (exit, stdout sha256 and first 400 bytes, report kind, live, CPU and wall seconds).
- `classes.tsv`: sorted by id, no timings or paths, so `--jobs 1` and `--jobs 4` give byte-identical files. Columns: id, class, status (BLOCKING, EXPECTED or empty), head checker code, head report kind, head live (a/b of build F), the same for the base, werr (head, base, both or -), the class and reason of each engine group, class key, tier and the axes.
- `summary.txt`: GRAMMAR, ORACLE, BASE and HEAD (sha256), PROFILE, CELLS, `AFFECTED n` with the counts by artifact, a REACH line per axis, `RUN n` (ids in `run_ids.txt`), NOT-RUN, SEEDS, CLASSES, `BLOCKING n`, `EXPECTED n`, DISAGREEMENTS, INFRA, `CPU-S` (selection, batches, confirmation, standalone, total), LOAD at start and end, JOBS. The same text goes to stdout, then one `BLOCKING-CELL`, `EXPECTED` or `INFRA` line per cell.
- `<out>/table.md`: the blocking and BASE-KEPT cells with class key, report kinds, live counts, checker codes and the statement. `<out>/rows.md`: the BASE-KEPT cells by class key, as FINDING-line drafts. The programs, C files and executables are deleted after their runs.

## The round log and `rounds` (study 5.9, ruling 118.39)

`--round-log FILE --round N --class-slice K` appends one JSON record: the round, head and base sha256, the grammar and oracle ids, BLOCK, HEAD-ONLY, HEAD-WORSE and ENG-NEW-REFUSAL counts, RIGHT, WRONG and REFUSED over K (head side right per `classify.right` over the AST C group), rho, the blocking ids with their classes, the ids of K that are right and that are not. `run.py rounds FILE` prints the table (round, BLOCK, RIGHT, WRONG, REFUSED, rho, NEW, FLIP, ESC; NEW and FLIP count against the record before it, whatever its round number) and the verdict. Once a record of round 2 or more exists it evaluates T1 (the hole moved: FLIP or NEW in rounds 1 and 2 and BLOCK_2 above 0), T2 (BLOCK_2 not below BLOCK_1, above 0) and T3 (ESC in both rounds); any of them prints `STOP: re-plan`. Otherwise `one more round allowed` (round 3 is the last) or `done`. ESC comes from `probe` with `--round-log FILE --round N`: a blocking probe that is no cell of the grammar adds an escape record.

## probe

`run.py probe` runs each program through the standalone pipeline on both binaries (the `let n = <digits>;` line rewritten to read the count from `arg(0)`; without such a line it runs at its written count) and prints its class and `class: <key>` of the cell whose loop statements are equal to its own (whitespace, the count line, the accumulator's name and letter case ignored), or `class: ESCAPE` when no cell of the grammar has them. A validator copies the `class:` line into its validation file.

## When things change

A new atom or tier makes grammar G2 (a released manifest never changes; a test asserts every G1 row is a G2 row). When the parser gains a kind, `forms.py --check` fails until it has an entry. A regression that a gate or a review finds in a cell classified OK is an oracle defect: check the two-build rule first. BATCH-DISAGREES more than rarely means the batch programs are dropped for that owner group.
