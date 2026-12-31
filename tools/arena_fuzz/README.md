# tools/arena_fuzz: arena soundness search (lane 110)

Status: current
Area: testing tools
Covers: tools/arena_fuzz, tools/gate.sh step arena_fuzz

Python 3 standard library only. After lane 111 the checker accepts no program with an arena parameter or handle value, so the BUG-dependent tests (oracle BUG_ASAN case, reducer, runtime guard) skip unless `CAIMAN_BIN` is a pre-lane-111 compiler. Needs `prototype/target/release/caiman-proto` (or `CAIMAN_BIN`) and gcc with ASan and UBSan. Work files go to `scratch/arena_fuzz/` (git-ignored; `ARENA_FUZZ_TMP` overrides), not /tmp.

The idea: the checker accepts or rejects an arena program; the emitted C built with AddressSanitizer says whether memory was freed too early. Accepted and sanitizer error is a soundness bug. Results and numbers: docs/measurements/ARENA_FUZZ_RESULTS.md. Decisions: DECISIONS 110.1 to 110.5.

| file | role |
|---|---|
| `oracle.py` | `oracle.py FILE.cm`: classes REJECT (code), OK, BUG_ASAN, BUG_DIFF, SKIP. C flags: `-O0 -g -DRT_FRAME_POISON -fsanitize=address,undefined -fno-sanitize-recover=undefined`. |
| `gen.py` | `gen.py SEED [-o FILE]`: deterministic program from a seed (skeleton, shape, carriers; see the module docstring). Lane 111 rewrote it to lexical forms: no arena parameter, no handle value, no `@a` (skeletons block_result, outer_var, field_store, question, send, spawn, isnot, borrow, dyn; shapes bytes, pkt, res; carriers identity function, block, alias, if, match). First line: `// arena_fuzz seed=N skel=S tags=...`. |
| `forms.py` | The AST kinds of prototype/src/parser.rs (ExprKind, Stmt, Pat) and a rule or reason for each; `forms_used(text)` detects them in a program. |
| `escapes.py` | The 13 escapes of review rounds 4 to 10 as tag sets and backlog ids. Since lane 111 none is producible by generation (they need arena parameters or handle values); each reproducer under `corpus/escapes` is REJECT. |
| `run.py` | `--seeds A..B` search; `--gate fast|full` the gate step; `--nightly` 20x seeds, new signatures to `lanes/queue/`; `--init-ledger LEVEL` rewrite the ledger (needed when `gen.py` changes); `--shrink-ledger` drop rows that stopped being BUG. |
| `reduce.py` | `reduce.py FILE.cm | --seed N [-o OUT]`: statement-level delta debugging that keeps the class and the sanitizer error kind. |
| `known_bad.txt` | The ledger: every generated seed and corpus program that is BUG, with signature and backlog id. It only shrinks. Empty since lane 111 (no generated or corpus program is BUG on the lexical checker). |
| `corpus/` | `escapes/` (15 reproducers of the 13 escapes, plus `r10_b1_fn_question_fill.cm`, the guard test reproducer since lane 035e made R4-B2 E0202) and `probes/` (the 216 trait-free probe files of the lane 035 reviews); `corpus_classes.tsv` has their class on main (`classify_corpus.py` rewrites it). |
| `guard_kernel.cm`, `guard_eval.py` | The arena guard (ARENA_SOUNDNESS_DESIGN.md section 4; the interpreter and the MIR executor guard by default, no flag, no feature build): the arena kernel for the cost measurement, and the count of BUG programs the guard makes loud without ASan (the C side is built with `-DRT_FRAME_POISON`). |
| `test_arena_fuzz.py` | Unit tests (determinism, completeness over the AST kinds, ledger shape, oracle classes, reducer, guard); run by the gate as `arena_fuzz_tests`. |

When the checker is fixed: run `python3 tools/arena_fuzz/run.py --shrink-ledger`, commit the removed rows with the fix (a shrink is celebrated, not hidden). When a new AST kind is added: add a rule or a reason to `forms.RULES`, and a production to `gen.py` if the kind can carry an arena value.
