# `caiman bind`: C11 Header Inspection, Contract Binding, Sanitizer Harness, and Crash-Isolated Workers

Status: current
Area: design
Covers: prototype/src/cbind.rs, prototype/src/main.rs

**Related backlog:** `B-2375`. **Related designs:** `docs/design/FFI_DESIGN.md` (stages F1, F2, F3, F4), `docs/design/CLASSIFIED_DESIGN.md`.

## 1. Purpose

`caiman bind` turns C11 headers and declarative `.cbind.toml` contracts into deterministic C11 ABI shims, idiomatic Caiman wrappers, sanitizer boundary probe harnesses, and crash-isolated worker binaries—using pure Rust `std` with zero new Caiman keywords, contextual words, grammar productions, or error codes (`+0` complexity ratchet).

## 2. CLI Commands

1. **`caiman bind inspect <header.h> [-o <out.cbind.toml>] [--lib <LibName>] [--link <lib>]`**
   - Parses C11 `typedef`, `struct`, `enum`, and function prototypes from `<header.h>`.
   - Pairs adjacent `(const uint8_t*, size_t)` -> `borrow Bytes`, `(uint8_t*, size_t)` -> `var Bytes`, and `(const char*, size_t)` -> `borrow Str`.
   - Identifies pointer-containing or forward-declared `struct`s as `handle` candidates and pure-scalar `struct`s as `repr_c` candidates.
   - Annotates PII-named parameters (`ssn`, `token`, `secret`, `password`, `email`, `pii`, `tax_id`, `account`) with `# candidate classified_sinks = [...]` hints.
   - Writes deterministic `.cbind.toml` to `-o` or stdout.

2. **`caiman bind generate <contract.cbind.toml> [--out-dir <dir>]`**
   - Deterministically generates four files (byte-identical across runs):
     - `<stem>_shim.h`: C11 header including `<header>` and declaring generated `cm_shim_*` symbols.
     - `<stem>_shim.c`: `_Static_assert` ABI verification (`sizeof`, `_Alignof`, `offsetof`, integer signedness), F2 handle closers, direct wrappers, and `isolation = "worker"` pipe/process supervisors.
     - `<stem>_worker.c`: Standalone worker binary entrypoint reading length-prefixed requests on stdin and dispatching to target C functions.
     - `<stem>.cm`: Idiomatic Caiman module (no `pub enum`/`pub struct`; `unique type` for `Bytes`-carrying F3 results; `resource type ... closes ...` handles; `Result[E, T]` error mappings; optional `--seed` stand-in bodies when `seed_standin = true`; and `Classified[T]` PII sink helpers).

3. **`caiman bind test <contract.cbind.toml> [--sanitize]`**
   - Generates `<stem>_shim.{h,c}`, `<stem>_worker.c`, and a C11 boundary probe `_cbind_probe.c` into an isolated temporary build directory.
   - Resolves the C compiler via `$CAIMAN_CC` -> ancestor search for `tools/macos/bin/cc` on macOS -> `cc`.
   - Compiles with `-std=c11 -Wall -Wextra -Wno-unused-parameter -Werror` (plus `-O1 -g -fsanitize=address,undefined -fno-sanitize-recover=all -fno-omit-frame-pointer` when `--sanitize` is given) and runs with `ASAN_OPTIONS=detect_leaks=1`.
   - Exercises `_Static_assert` layout verification, scalar boundaries (`0`, `1`, `-1`), `(NULL, 0)` buffers, valid 64-byte buffers, `max_probe_bytes` max-length buffers, `size_t` overflow guards, and `isolation = "worker"` subprocess invocations.

## 3. `.cbind.toml` Contract Schema

### Top-Level Keys

| Key | Type | Default | Meaning |
|---|---|---|---|
| `stem` | string | contract file stem | Output filename stem (`<stem>_shim.{h,c}`, `<stem>_worker.c`, `<stem>.cm`) |
| `lib` | string | PascalCase(`stem`) | `[foreign.<lib>]` and `Foreign[<lib>]` library name |
| `link` | string or list | `[]` | `-l<name>` libraries linked during `bind test` |
| `header` | string | *(required)* | Target C11 header `#include`d in `<stem>_shim.h` |
| `shim_header` | string | `"stdint.h"` | Standard header for `caiman.toml` `[foreign.<lib>].header` |
| `isolation` | `"none"` \| `"worker"` | `"none"` | Default call execution mode |
| `timeout_ms` | integer | `5000` | Default worker poll timeout in milliseconds |
| `seed_standin` | bool | `false` | Emit deterministic stand-in bodies for `--seed` / interpreter |
| `max_probe_bytes` | integer | `1048576` | Max buffer probe size for `caiman bind test` |
| `error_type` | string | `"BindError"` | Generated `Error` enum name |

### `[[type]]` / `[types.<Name>]`

- `kind = "repr_c" | "handle" | "enum"`
- `ctype = "..."` (C type expression used in `_Static_assert`s and casts)
- `closes = "..."` (required for `kind = "handle"`; target C release function)
- `reason = "..."` (contract statement for `@foreign(..., closes: ...)`)
- `size = N`, `align = N` (optional exact `_Static_assert` checks)
- `fields = [ { name, ctype, cm_type, offset, signed }, ... ]` (optional `offsetof` and `((ctype)-1) < 0` / `> 0` signedness checks)

### `[[fn]]`

- `name`, `symbol`, `reason`
- `blocking = true|false`, `deadline_ms = N` (`1..=600000` required when `blocking = true`)
- `result_struct`, `status_type` (for F3 `blocking = true` + `unique Bytes`: emits `unique type <ResultStruct> { status: <status_type>, buf: Bytes }`)
- `isolation = "none" | "worker"`, `timeout_ms = N`
- `ret`, `status_map = "none" | "nonzero_err" | "neg_err"`
- `classified_sinks = ["param", ...]`, `classified_policy = "redact" | "audit_reveal"`
- `params = [ { name, cm_type, c_type }, ... ]`

## 4. `isolation = "worker"` Protocol

- **Collision-Free Status Envelope**:
  - **F1/F2 (`blocking = false`)**: The generated shim takes a trailing `var Bytes` envelope (`env_p, env_n`) whose leading 4 big-endian bytes carry `iso_status` (`0 = Ok`, `1 = Invalid`, `2 = ForeignCrashed`, `3 = ForeignTimeout`) and remaining bytes carry return scalars/`Str` + updated `var Bytes` payloads—eliminating any collision with valid C return values (`-1000`, `-2`, `-3`, `INT64_MIN`).
  - **F3 (`blocking = true`)**: With `unique Bytes`, `status` in `unique type <ResultStruct> { status: Int32, buf: Bytes }` carries `0/1/2/3`. Without `unique Bytes`, the `.cm` wrapper allocates an internal 16-byte `unique Bytes` envelope.
- **Process Supervision**:
  - **Primary path**: Spawns `<stem>_worker` (named by `CM_<STEM_UPPER>_WORKER` or `CM_BIND_WORKER`) via `posix_spawn` with pipe `dup2`/`close` file actions, avoiding multi-threaded ASan/glibc allocator locks across `fork()`.
  - **Fallback path**: Calls hoisted `cm_worker_init()` before `fork()`, resets `SIGSEGV`/`SIGABRT`/`SIGBUS`/`SIGFPE` to `SIG_DFL` in the child, and exits via `_exit(rc)` so parent `atexit`/LSan handlers never run in the child.
  - **Timeout & Reap**: Parent sets `SIGPIPE` to `SIG_IGN`, writes `[op_id][req_len][payload]` over `req_pipe`, loops `poll()` bounded by `CLOCK_MONOTONIC` `timeout_ms` on `resp_pipe`, issues `kill(pid, SIGKILL)` on timeout, always reaps via `waitpid(pid, &wst, 0)`, and validates `ok_magic == 0x434D4F4B` before decoding results.

## 5. `Classified[T]` PII Sinks

- `classified_sinks` appends `[classified-sink: <param>, ...]` to the `@foreign` `reason:` string, surfacing every sink in `caiman-proto --foreign-audit` and `--audit`.
- Under `classified_policy = "redact"`, `<fn>_safe` accepts `borrow Classified[Str]`/`borrow Classified[Int]` and passes `std.classified.cls_mask_full(param)` (or `0` for `Int`).
- Under `classified_policy = "audit_reveal"`, `<fn>_safe` takes an audit `Channel[RevealEntry]` and metadata (`principal`, `kind`, `object`, `reason_code`), calls `std.classified.cls_reveal_str` / `cls_reveal_int` (never `__cls_unwrap`), and returns `Err(<ErrorType>::AuditRefused)` if the audit channel refuses the entry.

## 6. Reference Binding: Apache Arrow C Data Interface (`examples/ffi_cbind_arrow/`)

`examples/ffi_cbind_arrow/` binds `struct ArrowSchema` (`72` bytes, align `8`) and `struct ArrowArray` (`80` bytes, align `8`) as Stage-F2 `resource type` handles whose `closes` functions invoke Arrow's `.release` callbacks, with `_Static_assert` verification against `arrow_c_abi.h` and zero-copy `float64`/`int64` column buffer export, sum, and import operations verified under ASan+UBSan+LSan (`0` leaks).
