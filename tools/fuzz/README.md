# tools/fuzz: program fuzzing and the three-way differential (lane 026)

Status: current
Area: testing tools
Covers: tools/fuzz, prototype/tests/fuzz_corpus


Python 3 standard library only. Needs `target/release/caiman-proto` (or `CAIMAN_BIN`) and gcc.

| file | role |
|---|---|
| `gen.py` | Grammar-based generator. `python3 tools/fuzz/gen.py SEED [-o DIR] [--mutant]`. Deterministic from the seed. Typed, terminating, deterministic programs: ints of all nine widths, Bytes (fixed and growable), Slice, Vec/Map/Option (the std `vi_*`, `mi_*`, `Option[Int]`), structs, enums with `match`, `decode`, `Result` and `?`, `var`/`unique`/`borrow` parameters, arenas and Cells, riverflows (spawn, join, channels, a pipeline, race, retry, cancel), resources with `on_unwind`, and a two-package layout (`lib` and `app`). 80% of the programs are "safe" (every intermediate value is kept inside its type by interval bookkeeping, so they run to the end); 20% are "wild" (overflow, division by zero and bad indexes are possible and every engine must agree on the failure). `--mutant` adds one rule violation (26 kinds) that the checker must reject. |
| `run.py` | Driver. `python3 tools/fuzz/run.py --seeds A..B [--jobs N] [--budget SECONDS] [--c-every N] [--no-c] [--mutants] [--json FILE] [--keep DIR]`. Per program: AST interpreter, MIR executor, MIR after the O0 pass, MIR under two scheduler seeds, and the C backend (one plain build, -O0 and -O2 alternating by seed; every 8th seed also -O0 under ASan+UBSan, every 40th also -O2 under ASan+UBSan). Classes: `agree`, `expected-reject`, `rejects-valid`, `bug-miscompile`, `bug-sanitizer`, `bug-crash`, `unsupported`, `timeout`; for `--mutants`: `mutant-rejected`, `mutant-masked`, `bug-accepts-unsound`. |
| `reduce.py` | Reducer. `python3 tools/fuzz/reduce.py DIR [-o OUT.cm] [--reject]`: line-wise delta debugging, brace-block removal and unwrapping, literal shrinking, while the class and the first words of the detail stay the same. |
| `report.py` | Merges the JSON summaries into the tables of the handoff. |
| `test_fuzz.py` | Tests of the tools (determinism, feature coverage, reducer passes); run by the gate. |

Regression corpus: `prototype/tests/fuzz_corpus/{fixed,open,reject}` and `prototype/tests/fuzz_corpus.rs`.
The gate runs a short seeded run (300 programs, seeds 9000..9299, C backend on every 12th) as `fuzz_short`.
