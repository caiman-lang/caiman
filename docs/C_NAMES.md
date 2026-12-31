# C_NAMES.md: readable C names and `#line` in emitted C

Status: current
Area: compiler backend
Covers: prototype/src/cgen.rs, bench/callgrind_run.py, tools/graph.py

Source: lane 051 (DECISIONS 103.51). Before it, every emitted function was `f<N>`, `f<N>_new`, `f<N>_step`; stack traces, perf, valgrind, gdb and callgrind rows showed `f13`. Names are free at run time (symbols do not change machine code).

## 1. Scheme
- A function is named `<module>__<fn>`. `<module>` is the source file of the definition without `.cm`, relative to the repository root (nearest `.git`), each run of non-alphanumeric characters as one `_`, a leading digit prefixed with `m` (`broker/broker.cm` gives `broker_broker`, `std/data.cm` gives `std_data`). Without a source map (a unit test calling `cgen::emit` directly) the module is `cm`. Includes are textual (no namespace), so the file is the package-like unit available to the emitter.
- A plain function: `<module>__<fn>`. A state machine: `<name>_frame` (the frame type), `<name>_new`, `<name>_step`, `<name>_drop`.
- `<module>__<fn>` longer than 56 characters: the function name (cut at 40), the end of the module in the room left, and `__i<hash>` of the full name, so the function name stays readable. Monomorphized instances and closures do not exist yet; when they do, they add `__i<hash>` of their type arguments (never a counter).
- Example: `fn handle` in `broker/broker.cm` is `broker_broker__handle`, and as a state machine `broker_broker__handle_new`, `..._step`, `..._drop`, `..._frame`.
- The frame index stored in `f->h.fn` and the `case N:` of `rt_step_dispatch` stay numeric (a table index, not a symbol).

## 2. Uniqueness (C1)
1. Function names are unique in a program (a clash is the duplicate-definition error), so `(module, fn)` is unique.
2. `__` never occurs inside `<module>` (runs collapse), so `<module>__<fn>` parses back to the pair unless `<fn>` itself contains `__`.
3. The suffixes can meet another function (`foo` as a state machine has `foo_new`; a plain `foo_new` exists) and a name can meet a runtime symbol (module `rt`). The emitter counts all five names of every function, and every name of the runtime text, and gives `__i<hash>` (FNV-1a of base, module and fn, 5 hex digits) to any function whose names meet another's or the runtime's; the check repeats up to four times. No counter is ever used.
4. Reserved names: a name never starts with `_` (module starts with a letter or `m`), so the `__` and `_Upper` implementation namespaces are avoided; C keywords cannot appear because of the `<module>__` prefix.
5. Stability: a name depends only on the function's file and name (and the hash rule above), not on its position, so an unrelated edit in another function or file does not rename it; the determinism test and `tools/emit_identity.py` check it. Moving a function to another file renames it (by design: the file is the package).

## 3. `#line`
`#line N "file.cm"` is emitted before each function definition, each statement and each block tail expression, and `#line 1 "caiman_generated.c"` after each function so dispatch tables and `main` are not blamed on the last `.cm` line; with the file relative to the repository root and N the line in that file (the include expander's map). A sanitizer report, a gdb frame or a gcc diagnostic then points at the `.cm` file. `--no-line` after `--emit-c`, `--emit-c-split` or `--run-c` leaves the directives out; names stay. Default: on. gcc time with and without: see `lanes/done/051-HANDOFF.md`.

## 4. Consumers
`bench/callgrind_run.py` maps C names back to Caiman names (it still reads old `fN` C); `tools/graph.py` reads the already-mapped profile rows, so it needed no change; profile files keep Caiman names (`handle`, `handle_step`). Historic documents (PROFILE_*.md, LANGUAGE_GUIDE examples) keep their `fN` tables; a note says names changed.
