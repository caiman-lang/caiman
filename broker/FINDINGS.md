# FINDINGS: language gaps met while writing the Kafka-subset broker in Caiman

Status: current
Area: design
Covers: broker/broker.cm

See docs/design/LANGUAGE_GAPS.md for the index of all five language-gap lists.

Each finding has a file and line in `broker/broker.cm` (line numbers as of this commit), what it cost, and a
suggested language change. Compiler changes made during the port are listed at the end (C1 to C5).
Status: "worked around" means the broker source does it; "fixed" means the compiler changed.

## Gaps

- **F1 Integer width conversion (fixed, C1).** There was no way to turn an `Int` into `Int16`/`UInt8` or back,
  and `bytes_put_i16` accepted only a value already typed `Int16`. Every wire field needs an `Int`. Fixed by
  `bytes_get_be`, `bytes_put_be` and `widen` (CORE_CALCULUS R-BYT-7, R-BYT-8). Used in `be` (l.39-42) and
  everywhere else. Suggested: explicit checked conversions such as `Int.to(UInt8)`, plus a rule for the
  out-of-range case (a run-time error, as R-BYT-4).
- **F2 Cannot build an `IoError` (worked around).** `IoError::Failed` is only produced by the host; `IoError::Failed`
  in source is E1402 ("unknown variant"). The broker defines `enum BErr { Bad }` with
  `impl Convert[IoError, BErr] for IoError` (l.22-28) so that `?` still works. Suggested: allow `IoError::Failed`
  as an expression, or make `IoError` an ordinary enum with its one variant.
- **F3 The scheduler trace is always on stdout (worked around + C2).** Every event is printed as a
  `step N:` line, and `print` prints `prints:` lines. A server cannot keep stdout clean, and `print` cannot
  print a bare `READY` line. The C runtime is now line-buffered and takes `CAIMAN_TRACE=off|stderr` (C2), and
  `raw_line(Bytes)` prints a bare line (R-OUT-1). Suggested: a trace sink chosen by the program or its
  manifest, not an environment variable; and a `print` that writes its values without the trace prefix.
- **F4 No string building (worked around).** There is no string concatenation (`"a" + s` is a type error), no
  integer to text conversion and no bytes to `Str` conversion. The READY line is assembled from
  `bytes_from_str` pieces and the decimal digits made by `dec` (l.594-612) and `ready_line` (l.614-617).
  Suggested: `Str` concatenation, `int_to_str`, and `str_from_utf8(borrow Bytes)`.
- **F5 No string-to-int parse (worked around).** The port number and the policy come in as `Str`. `parse_int`
  (l.61-72) reads the digits through `bytes_from_str` and `bytes_get`. Suggested: `parse_int(Str): Result[..]`.
- **F6 No growable sequences (worked around; the index is a Bytes value).** (Lane 012: the index is dense now, one entry per batch, `ix_find`/`ix_pos`/`ix_stop`; the text below describes the sparse form.) The sparse batch index (one entry per
  about 4 KiB) is one Bytes value: a 24-byte header (count, last position plus one, segment end), then 16 bytes per
  entry, doubled by copy when full (`ix_seek`, the update in `scan` and in `owner`). Fetch scans from the index entry,
  not the whole segment (DECISIONS 75.3). Suggested: a `Vec[T]` (or `Array[T]`) with push and index, with the same
  ownership rules as Bytes.
- **F7 No stderr output (worked around).** Messages for bad arguments are printed by the wrapper
  (`broker/caiman-broker`), and failures exit with status 2 (l.664-676). Suggested: `eprint` (not traced).
- **F8 No directory or create-directory operations (worked around, not durable).** The wrapper creates the data
  directory with `mkdir -p`. The reference also syncs the directory after creating the segment, and the port does
  not (power-loss durability of the file creation is unproven). Suggested: `create_dir_all` and a directory `fsync`
  in the host layer.
- **F9 Missing operators (worked around).** There is no `<=`, `>=`, `&&`, `||`, `!`, `%` or bitwise operator. `ge`
  (l.75-82) replaces `>=`; the compression bits are `attrs - (attrs / 8) * 8` (l.149); the nested `if`s replace
  `&&`. Suggested: add `<=`, `>=`, `&&`, `||`, `!` and `%` (short-circuit for the boolean ones).
- **F10 Bytes leaked until exit (fixed in round 83 for the cases that leaked per request; the rule is still
  conservative, see F25).** A Produce leaked two blocks per request, measured with `CAIMAN_STATS=1` (live blocks
  +2 per request, `peak_live_bytes` +11 KB per request, RSS 1.7 MB to 133 MB after 12,000 requests). The causes:
  (a) the batch passed to `write_rebased` (11 KB): its parameter is `unique Bytes`, and the callee never owned a
  `unique` parameter (cgen.rs `gen_fn` looked for the surface name `Bytes`), while the caller's name is moved, so it
  is not freed there either. Fixed in the compiler (C9). (b) the empty `aux` buffer of each Produce, which the owner
  moves into `read_plans` on the Fetch branch: a name moved on any path is never freed (F25). Fixed in the source
  (`read_plans` takes `plans: borrow Bytes`). A Fetch leaked two empty blocks per request for the same reasons (the
  plan reply's `data`, and the owner's `data` on the plan branch); fixed in the source (`take_data`, and `do_plan`
  takes `unused` so that it frees the buffer). After the fixes, live blocks are 28 (one connection) and 80 (eight)
  at 500 and at 2,000 requests, for Produce and for Fetch. Test: `prototype/tests/leak_broker.rs`.
- **F11 `exit` is not a diverging expression (worked around).** `exit(2)` has type unit, so a `match` arm cannot
  return a value after it; `file_open` results are matched in unit arms (l.647-676) instead of bound with `let`.
  Suggested: give `exit` the type `Never` (the checker already has `Ty::Never` for loops that never end).
- **F12 A resource cannot be matched (worked around).** R-MAT-3 (E0115) rejects `match tcp_accept(l) { Ok(c) => .. }`
  because the scrutinee holds a unique `Conn`. The accept loop uses `accept_one(l)?` (l.619-621) and `?` is allowed
  because the loop borrows the listener. Suggested: the move rule for `match` on a unique scrutinee, which 26.2 names
  as its reversal trigger (the port has now fired it).
- **F13 A `?` that leaves while a resource is open is E0107 (worked around).** Functions that own a file or
  listener close it on each path, or hand it to a function that borrows it (`scan_file`, `start` l.647-660).
  Suggested: unwinding of an owned resource on `?` (as `cancel` does), so the early exit needs no hand-written close.
- **F14 Reading a unique field is a borrow (worked around).** `r.data` of a `Reply` cannot be moved into a
  variable (E0110, R-OWN-11). `take_data` (l.31-34) destructures instead. Suggested: `let data = take(r.data)` as a
  move out of a field of an owned value, or the destructuring form used in the owner (l.300).
- **F15 Borrow passed on to a borrow parameter (fixed, C3).** A parameter `b: borrow Bytes` passed to another
  `borrow Bytes` parameter was E1401 ("expected Bytes, found unique Bytes"): the borrow side kept the inner unique.
  Fixed in types.rs (coerce). `cat`, `frame` and `batch_at` rely on it.
- **F16 Result with a unique payload needs `Result`-returning helpers (worked around).** Stated with F12 and F13.
- **F17 `print` multi-value output is one trace line (note).** Not a blocker; the trace is noise for a server (F3).

## Compiler changes made (all with tests; cargo test green, zero warnings)

- **C1** `bytes_get_be(borrow Bytes, Int, Int): Int`, `bytes_put_be(unique Bytes, Int, Int, Int)`, `widen(x): Int`
  (any fixed-width integer). types.rs (`bytes_call`, new `BArg::Width`), checker.rs (`is_bytes_builtin`), interp.rs,
  cgen.rs (`bytes_call`, `rt_bytes_get_be`, `rt_bytes_put_be`). Rules R-BYT-7, R-BYT-8 in docs/spec/CORE_CALCULUS.md.
- **C2** Runtime: stdout line-buffered (`setvbuf`, `_IOLBF`) and a SIGTERM handler that calls `_exit(0)`, both in
  `rt_init_process` (cgen.rs; called from the emitted `main`). The trace sink follows `CAIMAN_TRACE` (`off`,
  `stderr`, default stdout). `raw_line(Bytes)`: a bare stdout line (types.rs, checker.rs, interp.rs, cgen.rs). Rules
  R-OUT-1, R-OUT-2. The SIGTERM handler applies to every emitted program (a behaviour change for all programs:
  SIGTERM now exits 0 instead of the default signal status). Decision 30.5.
- **C3** types.rs `coerce`: strip the inner `unique` of a borrowed source (reborrow of a borrow parameter).
- **C4** `docs/spec/CORE_CALCULUS.md`: rules added; the resolved round-13 contradiction list moved out to keep the calculus
  plus concepts under 9,000 words (now 8,991). DECISIONS.md round 30 (broker port) records 30.3 to 30.5.
- **C5** Tests: `prototype/src/rule_tests.rs` (R-BYT-7, R-BYT-8, R-OUT-1 ok and fail cases).
- **F18 A moved value cannot be used again in a loop, even when reassigned (worked around).** `ix = update(ix, ...)`
  inside a `while` is E0114 (R-LOP-3). So the index is updated inline (in `scan` and in `owner`), with builtins on a
  plain `var`, and the owner's per-request values are moved only once per iteration. The same index update is
  written out twice; a shared helper would have to take the index by value.
- **F19 No mutation through a parameter (worked around).** A `Bytes` changes in place only through a builtin on a plain
  `var` or a `unique` parameter (R-BYT-1), and passing a `unique` value to a function moves it. A helper cannot change
  the caller's buffer in place. Suggested: a `var` parameter mode (`fn f(b: var Bytes)`), which 76.2 does not name.
- **F20 No slices or views of Bytes (the copy is the language's).** A Produce's records are sent to the owner as their
  own Bytes (`sub`), because the channel moves an owned value and a range of a buffer cannot be moved. So a Produce
  copies its records once. Suggested: a borrowed view `Bytes[off, len]` that a channel can carry, or a `Bytes`
  range argument to `file_append` (the builtin already takes an offset and a count).
- **F21 A Result with a unique payload cannot be matched (worked around).** `scan_file` returns `Scan` (unique)
  directly and exits with status 2 on an I/O failure, instead of `Result[BErr, Scan]` matched in `start` (R-MAT-3).
- **F22 (round 83: the plan reads one window, not one header per batch).** Before round 83 the plan read a 27-byte
  header per batch (about 51 `pread` calls per Fetch). Now `do_plan` reads one window from the index entry (at most
  maxb + 4 KiB, capped at 4 MiB) and reads the headers from it; a header outside the window is read alone. A Fetch
  is now 2 `pread` calls (the window and the one range into the reply). The window is the same size as the range
  when the range reaches the end of the log (the benchmark's fetches do: about 50 batches are left after a random
  start), so a Fetch then copies about 0.55 MB more and zeroes about 0.55 MB more per request. The
  one-copy version needs the reply frame to hold the window, and the frame layout is per partition, so it is not
  done (DECISIONS 82.3 (b) is met for the syscall count, not for the byte count). The earlier note follows.
  **F22 A fetch reply cannot be built in place without one call per partition (worked around).** A unique frame moved
  into a call inside the partition loop is E0114 (F18). So the connection sends one call per Fetch: a plan table
  (40 bytes per partition: error, high watermark, start, length, offset in the frame) and the frame, both moved once;
  the owner reads each range into the frame. The frame's size is known only after the plan pass, so the plan pass
  comes first (two passes over the request).
- **F23 `bytes_put_be` on a `let` binding (E0113).** Every buffer that is written must be a `var`; `let` buffers that
  are only read are fine. Found while writing the plan table (the rule is R-BYT-1).

## Compiler and runtime changes, round 83 (C9 to C13)

- **C9** `unique Bytes` parameters are owned by their function, as plain `Bytes` ones are (cgen.rs `gen_fn`). Before,
  a buffer moved into a `unique` parameter was never freed (the Produce leak, F10 (a)). Test:
  `prototype/tests/diff_c.rs` `unique_bytes_parameter_is_freed_by_the_callee` (fails without the change: 7 live
  blocks against 5).
- **C10** File append is `write(2)` on a file opened with `O_APPEND` (`rt_file_open`, `rt_file_create`): the
  per-append `lseek` and the `pwrite` position are gone, and the kernel keeps the position. The read-only guard of
  `file_open_read` is the kernel's: a write on an `O_RDONLY` descriptor fails with `EBADF`, so no flag is needed. An
  empty append still checks the flag, because it writes nothing (`rt_fd_read_only`, which the truncate guard also
  uses).
- **C11** Syscalls: the next read on a descriptor waits for readability first (no `EAGAIN` read) after a short read
  or after a write to it (`rt_short_fd`, cgen.rs `rt_tcp_read`/`rt_tcp_write`). A wait is always safe. Measured: the
  `EAGAIN` reads of an idle connection go (1.0 `poll` per request replaces 0.31 `poll` plus 0.31 `EAGAIN` reads).
- **C12** Size-class free list (cgen.rs `rt_blk_get`, `rt_blk_release`): blocks up to 64 KiB are kept per power-of-two
  class (up to 256 per class), reused by the next block of that class, and freed at exit. It is compiled out under
  AddressSanitizer, so ASan still sees every free. Counts (`allocs`, `frees`) are unchanged: the pool changes the
  cost of an allocation, not the number. Test: `prototype/tests/pool_runtime.rs` (reused buffers are zero; no block
  left behind).
- **C13** `bytes_zeroed` in `CAIMAN_STATS`: the bytes each block and frame asks `calloc` to clear (the requested size;
  the stats line gets the field after `bytes_copied`). Test: `crc_runtime.rs` now reads the field by name.

## Round 83 (leak, Fetch plan, per-connection buffers, syscalls): what the language prevented

- **F24 A per-connection buffer cannot be filled by a helper (worked around; the reads are inline in `serve`).** A
  helper that fills a buffer must take it by moving it in and returning it (as `read_plans` does for the frame), and a
  moved value cannot be reused in a loop even when reassigned (F18, E0114). So `serve` reads the header and the body
  itself, with `tcp_read` on plain `var` buffers, which the builtins borrow. Suggested: a `var` parameter (F19), or a
  borrowed slice of a buffer (F20), which would let `read_into(c, rb, n)` fill the connection's buffer.
- **F24b A buffer's length is its size (not worked around; a limit).** `bytes_len` is the buffer's size, and the
  handlers take the whole buffer as the message, so a read buffer that is larger than the request cannot be reused:
  `serve` keeps the buffer when the request size is unchanged and allocates a new one when it differs. A grow-only
  buffer needs the length passed as an argument (the handlers would take `n`). The write side is not reused: the
  builders (`be`, `cat`, `frame`) make a new buffer per piece, so a Produce reply is about 20 of its 31 allocations.
  Suggested: a builder that writes into a `var` buffer at an offset (`bytes_put_*` exists), returning the next offset.
- **F25 A name moved on any path is never freed (the conservative rule, not fixed in the compiler).** cgen.rs
  `moved_names` marks a name as moved if any use of it is a move, and a moved name is never owned by its scope, so
  it is freed by nobody. In the owner, `aux` is moved on one branch only and leaked (one empty block per Produce, now
  fixed in the source); `data` is moved on two branches, and a Fetch's empty buffer leaked. The fix that the language
  needs is flow-sensitive: clear a moved-from `Bytes` place (`place.p = NULL` after copying it to a temporary) at each
  move, and free every owned binding at scope exit (the free is a no-op on a cleared place). This needs every move site
  to go through `expr_mv` (cgen.rs), which is the audit; not done this round. Until then, pass the buffer to a
  function that ignores it (as `do_plan`'s `unused`), or borrow it where the callee only reads.
- **F26 Syscall counts (measured, one connection, 1,500 Produce requests).** Per Produce: `write` 1.0 (was `pwrite`
  1.0 plus `lseek` 1.0 plus `fcntl` 1.0), `read` 2.0 (was 2.31, with 0.31 `EAGAIN`), `poll` 1.0 (was 0.31), `sendto`
  1.0. Total 5.0 (was 6.69). The remaining `poll` is the wait for each request's first byte, which the loop cannot
  avoid without a read-ahead buffer (one read for header and body), a bigger change; not done.

## Compiler changes, round 75 (C6 to C8)

- **C6** Runtime CRC-32C: the SSE4.2 `crc32` instruction (`_mm_crc32_u64` on 8-byte loads, `_mm_crc32_u8` for the tail)
  is selected at startup by `__builtin_cpu_supports("sse4.2")`, and the table path is kept as the fallback.
  `CAIMAN_CRC=table` forces the table. Only on x86-64 little-endian builds; other targets always use the table.
  cgen.rs (`rt_crc_hw`, `rt_crc_select`). Test: `prototype/tests/crc_runtime.rs` (both paths, a static build, the
  check value 0xE3069283, lengths 0 to 70 at offsets 0 to 9), and `tests/programs/bytes_4b_ok_crc32c_random.cm`
  (interpreter against C under ASan and UBSan).
- **C7** `bytes_copied` (DECISIONS 52.3) in `CAIMAN_STATS`: bytes moved by `bytes_copy`, `bytes_from_str`, `Str`
  concatenation, host reads and writes (files and sockets). One branch when off. Test in `crc_runtime.rs`.
- **C8** The split-build runtime reader (cgen.rs `split_runtime`) treats a line that starts with `static` as a global;
  the CRC helper is written `static inline` so it stays in the header. `tests/host_c.rs`: two tests built the same
  program name in parallel (a race); each build now has its own file names.

## Client-misbehaviour scenarios (DECISIONS 102.4)

The broker test suite covers the six client scenarios that DECISIONS 102.4 requires. Each line names one scenario and the test that covers it.

- clean close: `bench/b5b_broker_test.py` fetch_then_close, modes at once, read 100, pause
- reset: `bench/b5b_broker_test.py` fetch_then_close, mode reset (SO_LINGER 1,0 then close)
- half-close: `bench/b5b_broker_test.py` fetch_then_close, mode shutdown
- slow: `bench/b5b_broker_test.py` fetch_then_close, mode slow (64 KiB at 1 KiB a read)
- split frames: `bench/l141_pipeline_test.py` main, checks "header split 1+3 bytes", "header split 2+2 bytes", "body split in two reads" and "boundary inside the next prefix" (`split_header` is the docstring's label, not a function)
- pipelining: `bench/l141_pipeline_test.py` main, checks "produce pipelined N deep" (N = 2, 8 and 64) and "api, metadata, fetch, produce pipelined in order" (`pipeline_2_8_64` is the docstring's label, not a function)

