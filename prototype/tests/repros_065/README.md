# Lane 065e reproducers (Opus review round 5)

Status: current
Area: tests
Covers: prototype/tests/repros_065

- `ice13_self_goto_and_mutual_musttail.cm`: finding 1. gcc -O2 crashed (cc1 SIGSEGV) on a function that held both a
  `goto` to its top (self tail call) and a musttail (mutual tail call). Prints 16. Test: `tests/fuzz_tail.rs`.
- `dl_self_deadline_85.cm`: finding 2. A tail call charged one operation less of the `on_unwind` deadline than main's plain
  call: main prints `start / main done`, the pre-065e build printed `start / 6 / main done`. Test: `tests/tail_sweep.rs`
  (the whole deadline sweep) and `tests/tail_ticks.rs`.
