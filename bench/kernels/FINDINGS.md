# Kernel bench: language gaps and findings

Status: current
Area: measurement
Covers: bench/kernels

Written while building K1 to K4 (run_kernels.py, smoke run at `--scale small`). Each item is a gap in the
language or the prototype that the kernels hit, with the workaround used and a suggested change. Nothing here
changes `prototype/src/cgen.rs` or the runtime; these are proposals for the owner.

## Language gaps hit

1. **No number from arguments.** `arg(i)` returns `Str` and there is no string-to-Int conversion, so the sizes
   cannot come from the command line. Workaround: `static N: Int = ...;` in each kernel, and run_kernels.py
   writes a copy with another N for `--scale small`. Suggest `parse_int(s: Str): Result[ParseError, Int]`
   (or `arg_int(i)`).
2. **Missing operators.** The lexer has `<`, `>`, `==`, `!=` and no `%`, `<=`, `>=`, `&&`, `||`, `&`, `|`, `^`,
   `<<`, `>>`. Workarounds: mod is `x - (x / m) * m`; `a <= b` is `a < b + 1`; the bitmap test is
   `(byte / 2^k) - ((byte / 2^k) / 2) * 2 == 1` with the power built by a loop. Suggest `%`, `<=`, `>=`, `&&`,
   `||` at least, and the bit operators for Int and UInt types (bitmaps, varints and hashes all need them).
3. **No integer to decimal text.** With `CAIMAN_TRACE=off` (needed so 10^6 channel steps are not traced) a
   `print` writes nothing, and `raw_line` takes only `Bytes`. Every kernel therefore carries a hand-written
   20-digit formatter (`emit`, four copies). Suggest `raw_int_line(tag: Int, v: Int)` or `raw_line` taking `Str`
   and `Int`.
4. **A `unique` Bytes cannot be lent to a helper.** Passing a `var` or `unique` buffer to a user function with
   a `unique Bytes` parameter moves it (R-OWN-2), even when the function returns it, so later uses fail with
   E0102. K2 therefore inlines the varint writer and the encoder into `main`. Suggest a mutable-borrow
   parameter kind for user functions (`mut Bytes`), mirroring what the builtins already do (R-BYT-1 makes
   mutation a property of the place, not of the move).
5. **`?`, `exit` and `return` with an open file are E0107.** Any early exit in a function that owns a `File`
   is rejected, so K4 has a body helper that takes `borrow File` and a wrapper that closes the file before the
   `?` (the same shape as tests/host/files.cm). Suggest a scoped form, for example `file_scope(path) { h => ... }`
   that closes on every exit, or let `?` pass when the resource is closed by `on_unwind`.
6. **`file_open` creates a missing file (R-IO-1).** A mistyped path in K4 produced a zero-length file, a
   checksum of 0 and exit status 0 (checked). Suggest `file_open_read(path)` that returns `IoError` when the
   file does not exist; the runner only passes paths it has just generated, so the bench is not affected.
7. **No view or slice type for Bytes.** K4 variant C ("hand out views") can only use an offset into the
   whole-file buffer, with no type that says the offset is a borrowed window. Suggest `bytes_view(borrow b, off,
   n)`: a borrowed window that the checker can track (this is also what the fixed-record decoders need).
8. **Arena budget must be a literal (E0206).** K4 variant A writes `arena a budget 268435456`, the largest
   Bytes buffer, instead of the file size. Suggest a budget that is a constant expression of `static`s, or
   a budget checked at the first allocation (the run-time check R-REG-8 already exists).
9. **Bytes limit 2^28.** The 256 MiB K4 file is exactly the limit, so variants A and C cannot read a larger
   file whole. This is the design (DECISIONS.md 52.4 and 27.3), not a bug, but the owner should know the
   bench cannot scale K4 past 256 MiB without chunking.
10. **Static initialisers are literals (R-SND-7).** The input size cannot be computed from another static; K1 and
    K2 compute their sizes in `main`, which is fine, but a static total cannot be derived.
11. **Mixed widths need `widen`.** `bytes_get` returns UInt8, so `widen(bytes_get(b, i)) + k` is needed in
    every place a byte meets an Int. This is intended (R-BYT-8); it is listed for the ergonomics review only.

## Findings that are not gaps

- The interpreter (`caiman-proto file.cm`) simulates host files in memory and does not read the real file.
  File programs (K4) must be built with `--emit-c` and gcc; running them through the interpreter gave a checksum
  of 0 for a 4 MiB file (verified). Only the C backend is used in the bench.
- The checksum check on K3 and K1 is the cross-check that matters: the Caiman and Rust versions generate the
  same input with the same formulas, so equal checksums show the programs compute the same thing, not that
  the formulas are right. The formulas are simple enough to check by hand at small N (K1 small: sum 37496314464
  over 24998 rows, K3 small: 50005000 = 10000 * 10001 / 2).
- `ru_maxrss` from `wait4` in a Python parent is not per child (Linux reports the largest child RSS reaped so
  far, and a child also inherits its forker's RSS at exec). run_kernels.py therefore measures each run through
  a 1 MB C launcher; with a Python launcher every number was the Python runner's 15 MB. Not a language issue,
  recorded because the owner may write other runners.

## Unverified

- Nothing is a performance claim. The smoke run was on a loaded machine (1-minute load 11 to 14); its wall and
  CPU numbers are noise and are labelled as such in results.txt. Full sizes were not run.
- DECISIONS.md 52.2 predictions for K4 (peak of A between F+R and 1.1(F+R), B between R and R+4 MiB, C between
  F and F+2 MiB) are not evaluated: they need the full 256 MiB run. At small scale the peaks were A 6.6 MiB,
  B 3.6 MiB, C 5.9 MiB (RSS, including the runtime), which is the same ordering but not the predicted ratio.
- K1 with checks off: not built; no flag exists (checked arithmetic and Bytes bounds checks are always on in
  cgen.rs). Skipped as the task said.
- K2 times include input generation in both languages (symmetric, but it is part of the measured wall time).
- K3 "same" is a single-thread VecDeque baseline with no blocking, so it measures the data movement only; the
  mpsc variant is dominated by thread hand-off. Both are labelled as such.
- The gcc flags are `-O2 -lm`; the production build flags for emitted C were not checked.
- Caiman's `peak_live_bytes` (CAIMAN_STATS) counts runtime blocks, not bytes of RSS; the two are reported
  side by side and not reconciled.
