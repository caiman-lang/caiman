# Child test: protocol and pre-registered bars (lane 046)

Status: current
Area: language design, measurement
Covers: docs/design/SIMPLICITY_DOCTRINE.md section 7, tools/child_test/, bench/child_test/

Written and committed BEFORE the first scored run. Nothing in sections 2 to 5 changes after results exist; a change needs a new dated section that says what moved and why, and the old numbers stay.

## 1. What is measured

Learnability of the language as it is today (baseline), per layer 0 to 3 (docs/design/SIMPLICITY_DOCTRINE.md section 5), by a fresh Haiku agent that sees only that layer's excerpt of the guide. The agent score is the proxy for a child; a paper test with a human child replaces it when one is available. This lane measures; it does not change the compiler.

Today's language lacks several things the layers name (no `Float`, no `List[T]`/`Map`, no `Str` concatenation, no one-expression `fn f(x) = e`, no literal patterns, `main` must be `pub`). The excerpts therefore teach TODAY's equivalents (for example `vi_*` vectors for lists, `fn double(x: Int): Int { x * 2 }` for the equation form). Programs that the layer wants but today's syntax cannot express are not scored; they are listed as "missing feature" in the report. This keeps the baseline honest: the score reflects what a learner can do now.

## 2. Pre-registered bars (copied unchanged from docs/design/SIMPLICITY_DOCTRINE.md section 7)

| Layer | Cumulative excerpt line cap | Part A (predict the output, of 10) | Part B (fix, of 5) |
|---|---|---|---|
| L0 | 40 | 10 of 10 | 5 of 5 |
| L1 | 80 | 9 of 10 | 4 of 5 |
| L2 | 150 | 8 of 10 | 4 of 5 |
| L3 | 250 | 8 of 10 | 4 of 5 |

Three independent runs per layer. A layer's score for each part is the MEDIAN of its three run scores. A layer PASSES if both medians meet the bar. The baseline is expected to FAIL several layers; that is the point of measuring first. Failing a bar is a result, not a lane failure.

The doctrine's cap (40/80/150/250 lines, cumulative) is used, not the lane file's "about 150 lines for L0 and L1", because DECISIONS and the doctrine win a conflict and the stricter cap is the fairer test of "small".

## 3. Procedure

1. Excerpts: `tools/child_test/excerpts/L0.txt` to `L3.txt`, each cumulative (layer N contains layers 0..N) and within its line cap. They are copied from the guide where it already says the thing, otherwise written for the layer. Every program shown in an excerpt is run through the real compiler before the excerpt is committed. Excerpts are frozen before the first run (hash recorded in the results).
2. Programs: `tools/child_test/programs/L<n>/p01..p10.cm` (Part A) and `f01..f05.cm` (Part B, each a one-token mutant of a working program). A second disjoint set of the same shape lives in `programs_heldout/` for later rounds; it is NOT run in this lane. Every program at layer N uses only features introduced at layers 0..N.
3. Answer keys come from the real compilers: `tools/child_test/make_keys.py` runs each original program with the interpreter (`caiman-proto file.cm`) and through C (`--run-c`, gcc), requires identical program output after the guide's trace-stripping rule, and writes `key/<layer>/<id>.out`. A program whose two engines disagree is replaced, not scored. For Part B the key is the output of the unmutated program and the message given to the agent is the real compiler stderr for the mutant, verbatim.
4. Harness (`tools/child_test/run.py`): for each (layer, run) it starts one fresh agent per task, with model `haiku`, no tools, no repository, no compiler, no CLAUDE.md or memory context, working directory an empty temp directory. Prompt = fixed task wrapper + the layer excerpt + the one program (+ the compiler message for Part B). The exact prompt text, the excerpt sha256 and line count, the model id the CLI reports, the date and the compiler commit are saved with every answer. "Reads recorded" means: the excerpt hash and the full prompt are stored, and the agent had no way to read anything else.
5. Scoring is automatic. Part A: the agent's final line block must equal the key exactly after trimming trailing whitespace per line and trailing blank lines; a run-time error program is predicted by the exact word sequence of the printed lines up to the failure plus the line `ERROR`. Part B: the returned program is compiled and run (interpreter and C); it passes if it compiles with no error and its program output equals the key. Two attempts per fix are NOT allowed: one answer per task.
6. Order: layers and tasks run in a fixed order; no prompt is edited between runs; a task that fails for harness reasons (empty answer, tool error) is rerun once and both outcomes are logged; an infrastructure retry never replaces a wrong answer.

## 4. Failure classes (assigned by hand from the stored answers, once, after all runs)

- `syntax-surprise`: the agent wrote or read a construct wrongly because today's syntax differs from what it expects (`pub fn main`, `Shape::Circle`, `var` parameter, `;` rules).
- `output-noise`: the expected output was misread because of trace lines, the `note:` stderr line, or print formatting (spaces between arguments).
- `ownership-vocabulary`: the compiler message or the excerpt used a word from layer 4 and up (borrow, unique, moved, effect, arena, riverflow).
- `missing-feature`: the layer's idea cannot be written in today's language.
- `agent-error`: arithmetic or reasoning slip with none of the above.

## 5. Vocabulary check (by hand, over every diagnostic these programs trigger)

For every compiler message emitted for the layer 0 to 3 programs (all mutants, plus the stderr of every original program), list: program id, message, whether it contains any of `borrow unique moved effect arena riverflow ownership resource capability` or an error code outside the layer's code set (L0: parse, E1401, E1402; L1: + E1403; L2: + E1406, E1407, E1408; L3: + E0112, E1404, E1405, E1411, E1410), and any `note:` line on stderr of a program that compiled. Every offender is listed with its triggering program. The check is not a blocking bar for the score; it is a blocking item in the report (checks C3).

## 6. Provenance and output

Every result row carries: compiler commit, `caiman-proto` binary hash, model id as reported by the CLI, date, host (laptop, load average at start), excerpt sha256, run number. Results: `bench/child_test/results.tsv` (format in section 7) and `lanes/done/046-REPORT.md`.

## 7. Table format for `tools/layer_check.sh` (a later lane)

`bench/child_test/results.tsv`, tab separated, one row per (layer, part, run), header line first:

`layer  part  run  score  total  bar  commit  model  date  excerpt_sha256`

plus a summary file `bench/child_test/baseline.tsv`, one row per (layer, part): `layer  part  median  total  bar  pass(yes|no)  commit`. The ratchet reads `baseline.tsv`; scores may never regress below a recorded baseline.

## 8. Note (2026-10-12, after the runs)

The excerpt files were renamed from `.md` to `.txt` (content byte-identical, sha256 unchanged) so the docs linter does not require a status header inside text that is sent verbatim to the agent. No bar, program or procedure changed.

## 9. Round 2 (lane 044, dated 2026-10-13), written before the first round 2 run

Nothing in sections 2 to 8 changes; the round 1 numbers (`baseline.tsv`, `results.tsv` rows with set `programs`) stay and the ratchet keeps reading `baseline.tsv`. Round 2 measures the language after lane 044 (quiet output, `Float`, `Str` `+` and `len`, the equation form `fn f(x) = e;`, literal patterns, `main` without `pub`, the unary-minus fix). It is the same protocol (section 3: one fresh no-tools Haiku agent per task, one answer, automatic scoring, three runs per layer, medians) and the same bars (section 2, copied unchanged: L0 10/5, L1 9/4, L2 8/4, L3 8/4 against Part A of 10 and Part B of 5).

What moved, and why:
1. **Excerpts** `tools/child_test/excerpts_v2/` (built by `build_excerpts.py excerpts_v2`, within the same line caps 40/80/150/250; sha256 L0 `3801766257df7398...`, L1 `6ab22650670dff4f...`, L2 `26639737856d062f...`, L3 `a0938dc90d34b94d...`, full hashes in `results.tsv`). L0: `fn main` without `pub`; no sentence about `step` lines (they are gone); Float, `float`, `to_int`, `Str` `+` and `len`; the overflow sentence is split into "seen before running: error and nothing runs" and "happens while running: what was printed stays, then an error" (the round 1 report, decision (b)). L1: the equation form. L2: literal patterns. L3: only `pub` removed.
2. **Programs** `programs_v2/` (built by `build_v2.py`): the held-out set of round 1 (never run), with `pub fn main` rewritten to `fn main`, and these slots replaced before any run: L0 p08 (Float arithmetic), p09 (`Str` `+` and `len`), p10 (`float` and `to_int`), f02 (a mutant with one valid repair); L1 p08 (equation form), f04 (equation form without its `;`); L2 p08 and p09 (literal patterns on a number and on text), f01 (`->` for `=>`), f03 (a text pattern in a number match), f04 (a misspelled variant); the replaced Part B mutants have exactly one valid repair (round 1 report, decision (a)). L3 is the held-out set with only `pub` removed.
3. **Keys** come from the real interpreter and C (`make_keys.py --set programs_v2`), unchanged; there is no trace to strip.
4. **Comparison.** Round 2 uses different programs than round 1, so "before and after" is a comparison of layer scores, not of single items. Bars are the pre-registered ones; the result is reported as met or not met per layer and part, including a layer that was missed in round 1 (L0).
5. Output: `round2.tsv` (`aggregate.py programs_v2`), `vocab_programs_v2.tsv` (`vocab_check.py --set programs_v2`), and `lanes/done/044-HANDOFF.md`.

## 10. Round 3 (lane 045, dated 2026-10-13), written before the first round 3 run

Nothing in sections 2 to 9 changes: the same bars (L0 10/5, L1 9/4, L2 8/4, L3 8/4 against Part A of 10 and Part B of 5), the same protocol (one fresh no-tools Haiku agent per task, one answer, automatic scoring, three runs per layer, medians), the same excerpts (`excerpts_v2/`, byte-identical, sha256 in `results.tsv`). `baseline.tsv` and `round2.tsv` stay; round 3 writes `round3.tsv`.

What moved: (1) the compiler (lane 045: constant folding through `let` removed, rule ids and internal words out of the messages, `riverflow` out of a run-time stop of `main`, E1416 for a lowercase lookalike of a variant, `help:` lines on the common errors); (2) the programs: a FRESH set `programs_v3/`, written by a Haiku agent from the layer excerpts before any run, different from `programs`, `programs_heldout` and `programs_v2`, each Part B mutant meant to have one valid repair; the keys come from the real interpreter and C (`make_keys.py --set programs_v3`), a program whose engines disagree is replaced before the run. In every layer p06 is a run-time overflow after a printed line (the case that failed 3 of 3 in round 2).

Reported: per layer and part, median against the bar (met / not met), the vocabulary check (`vocab_check.py --set programs_v3` and `tools/layer_check.sh`), compared with round 2 as layer scores (the programs differ). Nothing here is changed after results exist.

## 2026-10-23: `import` replaces `include` (lane 158)

Programs and generated programs now write `import std.data;` where they wrote `include "std/data.cm";`. The L3 answer keys of `programs` and `programs_heldout` were regenerated with `make_keys.py`: an error line now counts in its own file (`at line 3`, not the expanded `at line 1185`), and the regeneration also brought six keys per set up to the current compiler, which had drifted before this lane (rule ids no longer printed, `help:` lines, `found `}`` for `found RBrace`, E0113 now E0112, `Some(2)` for `OptInt::Some(2)`). `programs_v2` and `programs_v3` have no key builder: only the expanded line numbers of their three L3 keys were changed (to `at line 4`); their other drift stays. The excerpts under `tools/child_test/excerpts*/` and the raw results are records of the runs made with `include`, and are not edited. A new run takes its excerpt text from the current guide (`docs/spec/LANGUAGE_GUIDE.md`).

## 2026-11-08: Round 4, held out, not run (lane 170, B-459)

`tools/child_test/programs_v4/L0..L3.txt` is the held-out set for round 4. (The "round 3" in the wording of B-459 was a stale label: programs_heldout was consumed to build programs_v2 and round 3 ran on programs_v3.) Written by a fresh Haiku agent that read only `tools/child_test/excerpts_v2` and the source format of `make_keys.py`, never `programs`, `programs_v2`, `programs_v3` or `programs_heldout`; it ran its programs through the compiler only to check that predict programs and originals run and mutants fail. Same shape as the other sets: per layer 10 predict programs and 5 Part B pairs, 80 generated files in `gen/programs_v4`, 80 key files in `key/programs_v4` (`python3 tools/child_test/make_keys.py --set programs_v4`, both engines agreeing).

- Single repair: `python3 tools/child_test/single_repair.py` shows 20 of 20 pairs of programs_v4 are one token apart with an original whose key is not ERROR (a note on programs_v3: 12 of 20 by the same token count; the eight others differ by more than one token under that count).
- Key hash: `cd tools/child_test/key/programs_v4 && find . -type f | LC_ALL=C sort | xargs sha256sum | sha256sum` is `c6e3e11f96f86b1a3cb1412b4ad9378343d86bd95e3188a49c6f310dde793e1d`.
- Held out: no author or agent of a later round reads `programs_v4` or its keys before that round. Not run in lane 170; the next child-test round uses it with `--set programs_v4 --excerpts excerpts_v2`.
- Known stale text: `excerpts_v2/L3.txt` still teaches `include "std/data.cm";`; the compiler says `import std.data;` (lane 158). The v4 L3 programs use `import`. Fix the excerpt before round 4 (it changes what the learner reads, so it is a round 4 decision).

