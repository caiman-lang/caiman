# `@export`, `--emit-lib`, and `--emit-c-lib`: freestanding C11 libraries and headers

Status: current
Area: compiler
Covers: prototype/src/types.rs, prototype/src/cgen_mir.rs, prototype/src/cgen.rs, prototype/src/main.rs, prototype/tests/export_c_lib.rs, prototype/tests/export_typed_slices.rs

Decision record: `DECISIONS.md` round 119 (`119.3`), advancing the C-callable export boundary (`B-2389`, `B-2486`, `B-536`, `B-733`) alongside `docs/design/FFI_DESIGN.md` §10 and §15.

## 1. `@export(symbol: "...")` attribute contract

`@export(symbol: "...")` marks a `pub fn` for C ABI export without introducing any new keyword, contextual word, grammar production, or error code (`tools/complexity_ratchet.py` stays `+0` across all counters).

### Schema rules (`E0707`, R-META-1)

- Registered function attributes are `@foreign` and `@export`; any other `@attr` on a function is `E0707`.
- `@export` takes a single named argument `symbol: "<c_ident>"` (positional arguments, unknown keys, duplicate `symbol:`, missing `symbol:`, or non-string `symbol:` are `E0707`).
- `@export` may not appear twice on the same function or alongside `@foreign` on the same function (`E0707`).
- `symbol:` must be a valid ASCII C identifier (`[A-Za-z_][A-Za-z0-9_]*`), unique across all `@export` functions in the program, and may not start with `rt_` or `cm_runtime` or equal `main` (`E0707`).

### Signature & effect rules (`E1505`, R-CTX-5; `E0203`, R-REG-3)

- Must be `pub fn`, have no type parameters, have an explicit return type (not `fn f(...) = expr;`), and have empty effects (both declared `with ...` effects and inferred effects on non-`pub` functions are checked and name the offending effect).
- Allowed parameter types (F1 + F1.5 export-stable set):
  - Scalars (`Int`, `Int8`..`Int64`, `UInt8`..`UInt64`, `Float`, `Bool`) passed by value (`int64_t`, `int8_t`..`uint64_t`, `double`, `bool`).
  - `borrow Bytes` -> `(const uint8_t* <p>, size_t <p>_n)`.
  - `borrow Str` -> `(const char* <p>, size_t <p>_n)`.
  - `var Bytes` -> `(uint8_t* <p>, size_t <p>_n)`.
  - Stage F1.5 zero-copy typed numeric slices (`B-2486`, see §2):
    - `borrow Slice[Float]` -> `(const double* <p>, size_t <p>_n)`.
    - `var Slice[Float]` -> `(double* <p>, size_t <p>_n)`.
    - `borrow Slice[Int]` -> `(const int64_t* <p>, size_t <p>_n)`.
    - `var Slice[Int]` -> `(int64_t* <p>, size_t <p>_n)`.
  - `var` scalars, `var Str`, `unique`/`own` `Bytes`/`Str`, bare `Slice[T]`, `Slice[T]` for any `T` other than `Float` or `Int` (such as `Slice[Str]`), structs (including `@repr(c)`), enums, `Vec`, `Option`, `Result`, foreign handles, host/user resources, and `dyn Trait` are rejected with `E1505`.
  - Any arena annotation `@a` in the signature (including `borrow Slice[Float]@a` or `var Slice[Int]@a`) is rejected with `E0203` alone (without `E1505`).
- Allowed return types: F1 scalars or `Unit` (`void`). `Bytes`, `Str`, `Slice[T]`, `Option[...]`, `Result[...]`, structs, enums, and handles are rejected with `E1505`.

## 2. Stage F1.5 zero-copy typed numeric slices (`B-2486`)

Stage F1.5 extends `@export` with zero-copy typed numeric slices over `Float` (`double`) and `Int` (`int64_t`) while keeping `+0` keywords, `+0` contextual words, `+0` grammar productions, and `+0` new error codes.

### C11 ABI mapping

| Caiman `@export` parameter | C11 prototype pair | Mutability & ownership |
|---|---|---|
| `borrow Slice[Float]` | `(const double* <p>, size_t <p>_n)` | Read-only view of caller's `double` array; 0 copies, 0 allocs |
| `var Slice[Float]` | `(double* <p>, size_t <p>_n)` | Fixed-length in-place writable view of caller's `double` array; 0 copies, 0 allocs |
| `borrow Slice[Int]` | `(const int64_t* <p>, size_t <p>_n)` | Read-only view of caller's `int64_t` array; 0 copies, 0 allocs |
| `var Slice[Int]` | `(int64_t* <p>, size_t <p>_n)` | Fixed-length in-place writable view of caller's `int64_t` array; 0 copies, 0 allocs |

### Compile-time guarantees (`+0` keywords, `+0` error codes)

- **Second-class slice type (`E0105`, `E1505`, `E0203`)**:
  - `Slice[T]` is second-class: it may not appear in struct fields, enum variants, type arguments (such as `Vec[Slice[Float]]` or `Option[Slice[Int]]`), or local `var` annotations (`E0105`).
  - `Slice[T]` may not be returned from `@export`, instantiated with non-`Float`/`Int` element types (such as `Slice[Str]`), or passed bare without `borrow`/`var` (`Slice[Float]`) (`E1505`).
  - Arena annotations `@a` on slice parameters (such as `borrow Slice[Float]@a`) fail with `E0203` alone (not `E1505`).
- **Fixed-length non-owning body rules (`E0101`, `E0112`, `E0113`, `E1401`)**:
  - `vec_len(s)` and bounds-checked element read `s[i]` work on both `borrow Slice[T]` and `var Slice[T]`.
  - In-place bounds-checked element write `s[i] = val` and `vec_swap(s, i, j)` work on `var Slice[T]` and are statically refused on `borrow Slice[T]` (`E0101` for `s[i] = val`, `E0113` for `vec_swap`).
  - Capacity-mutating operations (`vec_push`, `vec_pop`, `vec_clear`) are statically refused on `var Slice[T]` (`E0113`).
  - Whole-slice reassignment (`s = ...`) is statically refused on `var Slice[T]` (`E0112`).
  - `var Slice[T]` does not coerce to `var Vec[T]` (`E1401`), guaranteeing C's buffer pointer can never be reallocated, grown, or passed to `free()`.
- **Forwarding & Caiman-side aliasing (`E0118`)**:
  - Inside Caiman, `borrow Slice[T]` forwards to `borrow Slice[T]` or `borrow Vec[T]` helpers, and `var Slice[T]` forwards to `var Slice[T]` helpers.
  - Direct Caiman callers may pass `Vec[Float]` / `Vec[Int]` into `borrow Slice[T]` and `var Vec[Float]` / `var Vec[Int]` into `var Slice[T]` (enabling dual-use programs with `pub fn main()` for interpreter / `--run-mir` / `--run-c` / `--from-mir --run-c` parity). Passing the same `var Vec[T]` to conflicting `(borrow Slice[T], var Slice[T])` parameters in one call is statically rejected with `E0118`.

### Runtime safety, zero-copy ABI & caller contract

- **Wrapper validation & clean stops**:
  - Before entering the Caiman body, every typed slice wrapper validates `<p>_n <= (SIZE_MAX / sizeof(elem))` and `<p>_n <= (size_t)INT64_MAX` (else stops via `rt_fail_s("slice size out of range")`) and `(<p>_n == 0 || <p> != NULL)` (else stops via `rt_fail_s("null pointer for non-empty borrow Slice")` or `rt_fail_s("null pointer for non-empty var Slice")`).
  - Empty slices `(NULL, 0)` (and `(ptr, 0)`) are valid for all four forms.
  - Inside the body, negative or out-of-range reads, writes, and `vec_swap` indexes stop cleanly with exit status `1` and an `"index out of range"` message on `stderr`.
- **Zero-copy, zero-allocation marshaling**:
  - The `@export` wrapper constructs the slice header directly on the C stack pointing at the caller's pointer `<p>` with length `(int64_t)<p>_n`: `0` heap allocations (`rt_st_allocs` delta `== 0`, `alloc_grow == 0`), `0` `memcpy` calls (`rt_st_bytes_copied` delta `== 0`), and `0` `free()` calls on exit.
  - Writes through `var Slice[Float]` / `var Slice[Int]` land directly in the caller's C buffer.
- **Caller lifetime & aliasing contract**:
  - Caller-supplied pointers must remain valid and live for the entire duration of the synchronous `@export` call.
  - Any mutable `var Slice[T]` buffer must not alias any other slice buffer (`borrow` or `var`) passed to the same `@export` call.
- **Reusable caller-owned scratch workspace pattern**:
  - For allocation-free numeric inference (for example GBDT ensembles or multi-layer Wide & Deep residual rankers), callers allocate input feature slices (`borrow Slice[Float]`, `borrow Slice[Int]`), packed model weights (`borrow Slice[Float]`), a reusable scratch slice (`var Slice[Float]` / `var Slice[Int]`), and an output slice (`var Slice[Float]`) once on the host stack or heap and pass them across repeated `@export` calls. The Caiman kernel uses the caller's `scratch` slice for intermediate activations so `0` `Vec`s are allocated per call.

## 3. Library codegen (`cgen_mir.rs` and `cgen.rs`)

Both `--from-mir` (`cgen_mir.rs`) and AST emission (`cgen.rs`) share library mode (`emit_lib` / `emit_lib_with`):

1. **No `fn main()` required & library tree-shaking**: library files need not define `main`. If `main` or non-exported helpers exist (for dual-use testing), library tree-shaking (`prune_unreached_lib`) roots strictly at `@export` functions and `on_unwind` hooks so unreached `@foreign` helpers or `main()` are excluded, and `int main(...)` is never emitted. A file with zero `@export` functions fails with exit code `1` naming the file.
2. **Symbol visibility & collision avoidance**: internal Caiman functions receive the `__cm_impl_` prefix (plus collision disambiguation against `@export` symbols and `cm_runtime_*`). Exported functions and lifecycle entrypoints carry `CM_EXPORT_VIS` (`__attribute__((visibility("default")))` on GCC/Clang).
3. **Lifecycle**:
   - `void cm_runtime_init(void);` — idempotent initialization (`rt_init_process()` plus root `rt_tasks[0]` setup for error reporting).
   - `void cm_runtime_shutdown(void);` — idempotent teardown (`fflush(stdout)`, `rt_chan_tables_release()`, `rt_free_frames()`, `rt_buf_free(&rt_sb)`, `rt_release_all()`, resetting runtime tables without calling `exit()`), leaving 0 leaked bytes under LeakSanitizer.
4. **Safe buffer & zero-copy slice marshaling**:
   - `borrow Bytes` / `var Bytes`: validates `len <= RT_BYTES_MAX` and `len == 0 || ptr != NULL`, copies into a fresh `rt_bytes` block (`{NULL, 0}` for length 0), runs the Caiman function, checks `RT_BYTES_ARENA_CHK`, performs bounded copy-out `min(rt_bytes_len(b), len)` for `var Bytes`, and calls `rt_bytes_free`.
   - `borrow Str`: validates `len <= RT_BYTES_MAX`, `len == 0 || ptr != NULL`, and `rt_utf8_ok`, allocates a counted `rt_str` when `len > 0` (`{ "", 0, NULL }` when `len == 0`), calls the function, and calls `rt_str_release`.
   - `borrow Slice[Float|Int]` / `var Slice[Float|Int]`: validates `<p>_n <= (SIZE_MAX / sizeof(elem))`, `<p>_n <= (size_t)INT64_MAX`, and `<p>_n == 0 || <p> != NULL`, builds the stack slice header directly over `<p>` with `0` allocations, `0` copies, and `0` `free()` calls on exit (see §2).
   - Any runtime stop (`rt_fail_s`) prints the error to `stderr` and exits the host process with status `1`.
5. **Header (`<stem>.h`)**: generated with `#ifndef <STEM>_H` include guards, `<stdint.h>`, `<stddef.h>`, `<stdbool.h>`, `extern "C"` C++ guards, `cm_runtime_init`, `cm_runtime_shutdown`, and one C11 prototype per `@export` function in source order.

## 4. CLI usage

`--from-mir` is accepted before or after the mode flag:

- `caiman-proto [--from-mir] --emit-lib <file.cm> [--out-dir DIR]`
  - Emits `<out_dir>/<stem>.c`, `<out_dir>/<stem>.h`, and compiles `<out_dir>/lib<stem>.so` with `cc` (`CAIMAN_CFLAGS` or `tools/default_cflags.txt`), `-ffp-contract=off`, `-shared -fPIC -fvisibility=hidden`, and package link flags.
- `caiman-proto [--from-mir] --emit-c-lib <out_dir> <file.cm>` (also `<file.cm> --out-dir <out_dir>`)
  - Emits freestanding C11 `<out_dir>/<stem>.c` and `<out_dir>/<stem>.h` ready for embedding into static archives (`ar rcs lib<stem>.a <stem>.o` with `-ffp-contract=off -fvisibility=hidden`) or mobile/desktop C toolchains with zero external runtime dependencies or vendor lock-in.

## 5. Verification suites

- `prototype/tests/export_c_lib.rs` — Stage F1 `@export`, `--emit-lib`, `--emit-c-lib`, `Bytes`/`Str` marshaling, static `.a` archives, Python `ctypes`, symbol visibility, and runtime stops.
- `prototype/tests/export_typed_slices.rs` — Stage F1.5 `borrow`/`var Slice[Float|Int]` 4-engine + freestanding C11 parity, compile-fail matrix (`E0105`, `E1505`, `E0203`, `E0113`, `E0101`, `E0112`, `E1401`, `E0118`), 10,000-iteration ASan+UBSan+LSan zero-allocation and clean-stop harness, and release `-O2 -ffp-contract=off` latency benchmarks (`24fx10` L3 GBDT `< 0.50 us/call`, `16fx10` 2-block Wide & Deep with caller `var Slice[Float]` scratch `< 5.0 us/call`).
