# std/onnx: ONNX Runtime C API via POSIX dlopen, two-model cascade, and audited PII redaction

Status: current
Area: spec
Covers: std/onnx/caiman.toml, std/onnx/onnx.cm, std/onnx/cm_onnx.c, prototype/tests/onnx_ffi.rs

`std/onnx/` is a layer-2 package of its own (`onnx`, depending on `std` with `shared = ["std"]`): a program that does not import `std.onnx.onnx` has byte-identical emitted C and links no dynamic loader or ONNX Runtime symbols. An application imports it with `import std.onnx.onnx;`, lists `"onnx"` (and `"std"` when naming `RevealEntry` / `Classified`) in `depends` and `shared`, and declares `Foreign[Onnx]` on functions calling the FFI entry points.

Decision record: `DECISIONS.md` round 119 (`119.2`, resolving `B-732` and `B-1154` via `dlopen`-loaded ONNX Runtime with a self-contained C11 `mock_ort` harness).

## 1. Dynamic library lookup

`cm_onnx.c` loads `OrtGetApiBase` dynamically at `onnx_session_open` via POSIX `dlopen` / `dlsym`:

1. If `CAIMAN_ORT_LIB` is set and non-empty, only that path is opened (missing or unreadable paths fail deterministically with `OnnxError::LibraryNotFound`).
2. Otherwise, standard host paths are probed in order:
   - `/opt/homebrew/lib/libonnxruntime.dylib`
   - `/usr/local/lib/libonnxruntime.dylib`
   - `libonnxruntime.so`
   - `libonnxruntime.so.1`
   - `libonnxruntime.dylib`

No system-wide native ONNX Runtime installation is required to build or run `std/onnx` tests; hosts with `libonnxruntime` installed run native `.onnx` sessions using the same `OrtApiBase` / `OrtApi` vtable ABI (slots `0..99`).

## 2. Handle lifecycle and errors

`resource type OrtSession closes OnnxError { }` is a Stage-F2 foreign handle closed by `cm_onnx_session_close(void *)` exactly once on `.close()`, `with` block exit, or cancelled riverflow unwind. Leaving an `OrtSession` unclosed fails compilation with `E0107`.

`enum OnnxError { LibraryNotFound, ModelLoad, ShapeMismatch, RunFailed, AuditRefused, InvalidInput }` implements `Error` (`code: "onnx"`).

| Source | `OnnxError` |
| --- | --- |
| `dlopen` failure, missing `OrtGetApiBase`, or incomplete `OrtApi` table | `LibraryNotFound` |
| `CreateSession` failure or model with 0 inputs / 0 outputs | `ModelLoad` |
| Input `Bytes` size mismatch against `[rows, cols]`, output element-type mismatch, or small output buffer | `ShapeMismatch` |
| `OrtApi::Run` error status, invalid UTF-8 in OCR decode, or null tensor data | `RunFailed` |
| `cls_reveal_str` refused by a full `Fail`, `DropNewest`, or `DropOldest` audit channel | `AuditRefused` |
| Empty/NUL model path, non-positive tensor shape, or size overflow | `InvalidInput` |

## 3. Tensor inference, cascade arbiter, and PII gate

- **Tensor representation:** Caiman `Float` is IEEE-754 64-bit `double`, while ONNX `float32` tensors use packed IEEE-754 little-endian 32-bit floats in `Bytes` (`onnx_f32_set` / `onnx_f32_get` convert cleanly via `memcpy` without aliasing or alignment UB). `uint8` tensors pass raw byte buffers.
- **Public inference API:**
  - `onnx_session_open(model_path: borrow Str): Result[OnnxError, OrtSession] with Foreign[Onnx]`
  - `onnx_run_f32` / `onnx_run_f32_into` and `onnx_run_u8` / `onnx_run_u8_into`
  - `onnx_run_cascade[V: CascadeValidator]` / `onnx_run_cascade_u8[V: CascadeValidator]`: executes `primary`, checks `validator.accepts(out)`, and escalates to `fallback` when the primary output abstains; `fallback`'s output is validated with `validator.accepts(...)` too, and if both abstain the call returns `Err(OnnxError::RunFailed)`.
- **Classified OCR boundary & audited PII redaction:**
  - `onnx_ocr_run_u8`, `onnx_ocr_run_f32`, and `onnx_ocr_run_cascade_u8` return `Result[OnnxError, Classified[Str]]`. Attempting to pass unredacted OCR text to `print` or `log` fails at compile time with `E0406`, and `disk_write` fails with `E1002`.
  - `onnx_redact_pii(raw: borrow Classified[Str], audit: Channel[RevealEntry], principal: Int, object: Int, reason: Int): Result[OnnxError, RedactedOcrText] with Suspend` records a `RevealEntry` via `cls_reveal_str` (returning `Err(OnnxError::AuditRefused)` on full `Fail`/`DropNewest`/`DropOldest` channels without unwrapping), redacts emails, tokens, SSNs/phones/4+ digit runs, and emits the `opaque` `RedactedOcrText` struct.
  - `RedactedOcrText` is listed in `opaque = ["RedactedOcrText"]` (`E0706` on construction or field access outside `std/onnx`); callers read it only through `onnx_redacted_text` and `onnx_redacted_count`.

## 4. Verification

- `std/onnx/onnx.cm` inline `test` blocks verify `onnx_redact_pii` pattern redaction and `AuditRefused` on both interpreter and C engines.
- `prototype/tests/onnx_ffi.rs` builds `prototype/tests/onnx_ffi/mock_ort.c` in `scratch/onnx_ffi/` and verifies under plain and sanitized (`-O0 -g -fsanitize=address,undefined` with `ASAN_OPTIONS=detect_leaks=1`) builds: 200 open/run/close cycles (`live == 0`), `with` auto-close, cancelled riverflow unwind, close-then-cancel once, `E0107`, `LibraryNotFound`/`ModelLoad`/`ShapeMismatch`/`RunFailed`/`AuditRefused`, float32 & OCR two-model cascade fallback, `E0406`/`E1002`/`E0706` compile-fail gates, `--foreign-audit`, byte-identical non-importer C emission, and an optional probe when real `libonnxruntime` is installed.
