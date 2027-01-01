# `std/err` — Enterprise Errors, RFC 9457 Wire Codecs & Fail-Closed PII Firewall

Status: current
Area: stdlib
Covers: std/err/caiman.toml, std/err/err.cm, std/err/problem.cm, std/err/grpc_status.cm, std/err/firewall.cm

Internal errors gather structured breadcrumbs in scratch paper; callers outside only see safe public problem cards.

## 1. Package Boundary & Layering

`std/err` is a Layer 2 stdlib package (`depends = ["std"]`, `shared = ["std"]`, `opaque = ["AppError", "CauseBuf", "Problem"]`). External packages cannot construct or read the private fields of `AppError`, `CauseBuf`, or `Problem` (`E0706`), guaranteeing that `err_to_problem_firewall` is the sole constructor of wire-facing `Problem` values.

Modules:
- `std/err/err.cm` — `48 B` POD `AppError`, lazy `512 B` `CauseBuf` (`16 x 32 B` `CauseFrame` slots), `ProblemKind`, `CauseFrameKind`, `CauseFrameView`, causal wrapping, and typed inspection.
- `std/err/grpc_status.cm` — 17 `GRPC_CODE_*` constants (`0..16`), `GrpcSafeStatus`, exhaustive `ProblemKind <-> gRPC` bijection, and package-internal zero-allocation wire formatting primitives.
- `std/err/problem.cm` — `FieldViolation`, `ViolationBatch`, `opaque Problem`, exhaustive `ProblemKind <-> HTTP` bijection, `err_from_violations`, `problem_from_rest_decode`, and zero-allocation RFC 9457 JSON, gRPC trailer, and SSE terminal encoders.
- `std/err/firewall.cm` — `RevealContext`, `err_to_problem_firewall`, `err_scrub_obs_frames`, `err_format_obs_line`, and `err_reveal_diagnostic`.

## 2. `48 B` `AppError` & `32 B` `CauseFrame` ABI Layout

### 2.1 `AppError` (`sizeof == 48`, `_Alignof == 8` on LP64/LLP64)

`AppError` is a stack-carried value type with zero heap pointers and zero arena region tags (`Send`, travels in `Result[AppError, T]` across `?` without violating `E0202`/`E0203`):

| Offset | Field | C11 Type | Size | Semantics |
|---|---|---|---:|---|
| `0..24` | `root_code` | `rt_str` | `24 B` | Immortal static origin code (`h == NULL`), preserved across `?` via `error_code[E]()`. |
| `24..32` | `packed_meta` | `int64_t` | `8 B` | Bit-packed flags, `ProblemKind`, frame slice range, drop count, and `retry_after_ms`. |
| `32..40` | `domain_tag` | `int64_t` | `8 B` | Numeric sub-code (e.g., SQLSTATE `40001`, byte offset, upstream status). |
| `40..48` | `public_slot` | `int64_t` | `8 B` | `0` = unopted fail-closed `500`; `1..2` = `CauseBuf` slot; `< 0` = static canonical descriptor. |

Bit layout of `packed_meta` (bits `[62..64)` stay `0` so `packed_meta >= 0` unconditionally):
- `[0..4)` `ProblemKind` (`0..9`)
- `[4]` `has_public` (`0` = unopted -> `err_kind` returns `ProblemKind::Internal`)
- `[5]` `retryable` (seeded from `error_retryable[E]()`; clearable via `err_non_retryable`, set when `err_retry_after_ms(backoff_ms > 0)`)
- `[6]` `personal` (seeded from `error_personal[E]()`; **monotonically sticky OR**, never clearable)
- `[7]` `syntax_err` (`1` maps `ProblemKind::Validation` to HTTP `400` instead of `422`)
- `[8..20)` `chain_slot` (`1` marks attached `FieldViolation`s in `CauseBuf`)
- `[20..26)` `frame_start` (`0..15`)
- `[26..32)` `frame_count` (`0..16`)
- `[32..38)` `frame_dropped` (`0..63`, saturating past 16 frames with `0` panics and `0` extra allocations)
- `[38..62)` `retry_after_ms` (`0..16777215`, clamped)

### 2.2 Lazy `512 B` `CauseBuf` & `32 B` `CauseFrame` Records

- `cause_buf_new()` allocates **`0 B`** (`runtime_stat(0)` delta `== 0` on `Ok` paths; `cause_buf_allocated_bytes(buf) == 0`).
- On the first causal push (`err_context`, `err_with_kv_int`, `err_with_kv_bool`, `err_with_kv_code`, `err_with_kv_masked`), `CauseBuf` lazily allocates **one `512 B` slab** (`16 x 32 B` records = `64 x int64_t` words):
  - Word 0 (`0..8`): `line` `[0..16)` | `kind` `[16..24)` | `flags` (`retryable` bit 0, `personal_tainted` bit 1) `[24..32)` | `tok_len` `[32..40)`
  - Word 1 (`8..16`): signed 64-bit `int_val` (`KvInt` / `KvBool`)
  - Word 2 (`16..24`): inline up-to-8-byte big-endian token (`KvCode` / `KvMasked`)
  - Word 3 (`24..32`): reserved (`0`)
- Pushing frames `2..16` mutates the slab in place (`0` extra allocations). Pushing frames `17..64+` saturates cleanly by incrementing `frame_dropped` up to `63` (`0` panics, `0` extra allocations).
- `cause_buf_reset(buf)` resets logical cursors and string slots while keeping the `512 B` slab reusable (`0` global allocations post-reset).
- `err_with_kv_code` accepts only `1..24` bytes matching `[A-Za-z0-9._:-]`, substituting `"[INVALID_CODE]"` otherwise. `err_with_kv_masked` requires a `"****"` prefix, length `4..8`, and printable ASCII (`0x20..=0x7E`) in any tail bytes, substituting `"****"` otherwise. Passing `Classified[Str]` or `Classified[Int]` to any `err_with_kv_*` or `err_public` function fails compilation with `E1401`.

## 3. Closed `ProblemKind` Bijective HTTP & gRPC Mapping

All wire errors map through the closed 10-variant `ProblemKind` enum (`E1407` enforces exhaustiveness on every `match`):

| `ProblemKind` | HTTP Status (`syntax_err=false` / `true`) | RFC 9457 `type` URN | Canonical `title` | gRPC Code (`retryable=false` / `true`) | Reverse HTTP Ingress | Reverse gRPC Ingress |
|---|---:|---|---|---|---|---|
| `Validation` | `422` / `400` | `urn:caiman:problem:validation` | `Unprocessable Content` / `Bad Request` | `3` (`INVALID_ARGUMENT`) | `400, 413, 414, 415, 422, 431` | `3, 11` |
| `Unauthenticated` | `401` | `urn:caiman:problem:unauthenticated` | `Unauthorized` | `16` (`UNAUTHENTICATED`) | `401` | `16` |
| `Forbidden` | `403` | `urn:caiman:problem:forbidden` | `Forbidden` | `7` (`PERMISSION_DENIED`) | `403` | `7` |
| `NotFound` | `404` | `urn:caiman:problem:not-found` | `Not Found` | `5` (`NOT_FOUND`) | `404` | `5` |
| `Conflict` | `409` | `urn:caiman:problem:conflict` | `Conflict` | `6` (`ALREADY_EXISTS`) / `10` (`ABORTED`) | `409` | `6, 10` |
| `RateLimited` | `429` | `urn:caiman:problem:rate-limited` | `Too Many Requests` | `8` (`RESOURCE_EXHAUSTED`) | `429` | `8` |
| `PreconditionFailed` | `412` | `urn:caiman:problem:precondition-failed` | `Precondition Failed` | `9` (`FAILED_PRECONDITION`) | `412, 428` | `9` |
| `Timeout` | `504` | `urn:caiman:problem:timeout` | `Gateway Timeout` | `4` (`DEADLINE_EXCEEDED`) | `408, 504` | `4` |
| `Unavailable` | `503` | `urn:caiman:problem:unavailable` | `Service Unavailable` | `14` (`UNAVAILABLE`) | `502, 503` | `14` |
| `Internal` | `500` | `urn:caiman:problem:internal` | `Internal Server Error` | `13` (`INTERNAL`) | all other codes | `0, 1, 2, 12, 13, 15`, other |

## 4. RFC 9457 Wire Format, Validation Bridge & Injection Defense

- **Deterministic JSON (`problem_encode_json`):** Appends RFC 9457 `application/problem+json` directly into caller-owned `var Bytes` with **`0` heap allocations** in fixed key order: `type`, `title`, `status`, `detail`, `instance`, `code`, `trace_id`, `retryable`, optional `retry_after_sec` (when `> 0`), optional `field_errors` (when `field_count > 0`), optional `truncated_fields` (when `> 0`). Escapes `"`, `\`, `\b`, `\f`, `\n`, `\r`, `\t`, and `< 0x20` as `\u00XX`, and replaces ill-formed UTF-8 bytes with `U+FFFD`.
- **Value-free `FieldViolation` & `std/rest.cm` bridge:** `FieldViolation { field, code, message }` has no input-value slot so raw or `Classified` values cannot be echoed. `ViolationBatch` and `err_from_violations` cap stored violations at `MAX_PROBLEM_FIELDS = 32` and count excess in `truncated_fields`. `problem_from_rest_decode` maps `decode_code == 1` to HTTP `400` (`syntax_err = true`), `2..5` to `422` field violations, `6` (`unknown_key`) to `field = "_unknown_key"` without ever echoing the client's raw key string, `7` (`limit`) to `"PAYLOAD_TOO_LARGE"` (`domain_tag = 413`), and `< 1` or `>= 8` to an unopted fail-closed `500 Internal` error.
- **gRPC trailers (`problem_encode_grpc`):** Emits strictly four CRLF-delimited header lines (`grpc-status`, `grpc-message`, `x-problem-code`, `x-trace-id`) in `0` allocations, stripping `\r`, `\n`, and `\0` and replacing other control bytes with space. If a custom `detail` contained `\r`/`\n`/`\0`, `GrpcSafeStatus.message` falls back to the static canonical detail.
- **SSE terminal frame (`problem_encode_sse_terminal`):** Emits `event: problem\ndata: <single-line RFC 9457 JSON>\n\n` in `0` allocations with `0` embedded `\r`, `\n`, or `\0` bytes inside the `data:` line.

## 5. Fail-Closed PII Firewall & Audited Reveal Gate

`err_to_problem_firewall(buf, err, trace_id_hex, instance_path)` is the sole factory of `opaque Problem`:
1. **Unopted default `500`:** When `err_has_public(err) == false`, unconditionally returns `ProblemKind::Internal` (HTTP `500`, gRPC `13`, `code: "INTERNAL_ERROR"`, `detail: "An internal error occurred."`, `retryable: false`, `retry_after_sec: 0`, `0` `field_errors`), withholding `root_code`, `domain_tag`, and all `CauseFrame` data.
2. **Sticky `personal == true` redaction:** When `err_is_personal(err) == true`, strips any custom dynamic `.public(...)` detail string on wire and replaces it with `problem_canonical_detail(kind, syntax_err)`, preserving only value-free `FieldViolation`s and sanitized `trace_id_hex` / `instance_path`.
3. **Header/path sanitization:** Strips `\r`, `\n`, and `\0` from `public_code`, `trace_id_hex`, and `instance_path` before populating `Problem`.
4. **Telemetry scrubbing (`err_scrub_obs_frames`, `err_format_obs_line`):** Emits structured JSON breadcrumbs and log lines, rewriting every `CauseFrame` attribute recorded at or after `personal_tainted == true` (or all attributes when `err_is_personal(err) == true`) to `"[REDACTED]"`.
5. **Compile-time `Classified[T]` boundaries:** Printing or logging `Classified[T]` fails with `E0406`; writing to disk fails with `E1002`; passing `Classified[T]` into `FieldViolation`, `err_public`, `err_with_kv_*`, `obs_f_str`, or `err_to_problem_firewall` fails with `E1401`; forging or reading fields of `AppError`, `CauseBuf`, or `Problem` outside `std/err` fails with `E0706`.
6. **Audited reveal (`err_reveal_diagnostic`):** Delegates exclusively to `cls_reveal_str` (`std/classified.cm`), sending a `RevealEntry` synchronously over `audit_ch` (`__cls_audit_send`) and returning `Err(AuditFail::Refused)` whenever a `Fail`, `DropNewest`, or `DropOldest` channel is full.

## 6. Performance Ratchets (`P-ERR-1`, `P-ERR-2`)

- **`P-ERR-1`:** Unawakened `CauseBuf` allocates `0 B` (`runtime_stat(0)` delta `== 0`) on `Ok` paths; `1..16` causal pushes allocate exactly `1` `512 B` slab (`0` allocations post-`cause_buf_reset`, `live_delta == 0` under LeakSanitizer); `> 16` pushes incur `0` extra allocations and `0` panics.
- **`P-ERR-2`:** `problem_encode_json`, `problem_encode_grpc`, and `problem_encode_sse_terminal` make `0` heap allocations (`runtime_stat(0)` delta `== 0`); on release `C via gcc -O2`, `problem_encode_json` stays within `<= 1,200 instructions:u` per call and the full 8-frame `Err` + `err_to_problem_firewall` + `problem_encode_json` path stays within `<= 3,500 instructions:u` per call (verified in `prototype/tests/err_problem_bijection.rs`).

## 7. Quick Example

```caiman
import std.err.err;
import std.err.problem;
import std.err.firewall;

enum OrderErr { SoldOut }
impl Error for OrderErr { code: "E_ORDER" }

pub fn example_encode() {
    var buf = cause_buf_new();
    var e = err_lift[OrderErr]("E_ORDER_SOLD_OUT", 409);
    e = err_context(buf, e, "checkout.reserve", 24);
    e = err_public(buf, e, ProblemKind::Conflict, "SOLD_OUT", "Item is out of stock.");
    let p = err_to_problem_firewall(buf, e, "4bf92f3577b34da6a3ce929d0e0e4736", "/v1/orders");
    var body = bytes_with_cap(512);
    discard problem_encode_json(body, p);
}
```
