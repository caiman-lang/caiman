# Enterprise Error Handling and Unified Lifecycle Middleware Pipeline (`std/err`, `std/middleware`)

Status: draft
Area: stdlib-architecture
Covers: prototype/src/types.rs, std/rest.cm, std/http.cm, std/classified.cm, std/apm/, std/auth/, std/authz/, std/resilience/, docs/design/FAILURE_MODEL.md

**Date:** 2026-12-30 (base 31a40ea2a). **Builds on:** [DECISIONS.md](../../DECISIONS.md), [ARCHITECTURE.md](ARCHITECTURE.md), [FAILURE_MODEL.md](FAILURE_MODEL.md), [HTTP_REST_DESIGN.md](HTTP_REST_DESIGN.md), [CLASSIFIED_DESIGN.md](CLASSIFIED_DESIGN.md), [SIMPLICITY_DOCTRINE.md](SIMPLICITY_DOCTRINE.md), [STD_AUTH.md](../spec/STD_AUTH.md), [STD_AUTHZ.md](../spec/STD_AUTHZ.md), [STD_RESILIENCE.md](../spec/STD_RESILIENCE.md), [STD_APM.md](../spec/STD_APM.md), [STD_GRPC_IPC.md](../spec/STD_GRPC_IPC.md), and [STD_SSE.md](../spec/STD_SSE.md); coordinates with sibling drafts `D1` (Context, Cancellation & Structured Concurrency) and `D2` (`@wire` Compile-Time DI, Scoped Lifetimes & Applicative `Validated`).

---

## 1. Glossary & Simplicity Doctrine Admission

### 1.1 Glossary for the Owner

- **Riverflow:** Caiman's stackless, single-shard unit of concurrent execution (`G2`, `G7`), cooperatively scheduled at `Suspend` points.
- **DWARF stack unwinding:** The runtime table-walk mechanism used by C++, Java, and C# exceptions to search call frames when an error is thrown. Unwinding is cheap when no error occurs, but costs thousands of CPU instructions on failure paths, turning 4xx validation bursts into CPU denial-of-service vectors. Caiman returns explicit `Result[E, T]` values (`0` hidden throws, `0` unwinding).
- **Request arena (`arena req budget N`):** A bounded scratch-memory region (`runtime/rt_arena.h`) tied to one inbound request (`ReqScope`). Allocations advance an integer byte counter in `O(1)` and free together when the block exits, with zero tracing garbage collection (`0` GC) and compile-time escape checks (`E0201`–`E0204`).
- **Causal frame (`CauseFrame`):** A fixed-size 32-byte structured breadcrumb appended inside the request arena as an error bubbles up (`operation`, `file:line`, `code`, and one typed scalar or redacted-safe attribute), replacing Go's heap-allocating `fmt.Errorf("...: %w", err)` string concatenation.
- **RFC 9457 Problem Details (`application/problem+json`):** The standard HTTP JSON error document (`type`, `title`, `status`, `detail`, `instance`, plus typed extensions `code`, `trace_id`, `retryable`, and `field_errors`).
- **Bijective status mapping:** A deterministic two-way correspondence between Caiman's closed `ProblemKind` enum, canonical HTTP statuses, and canonical gRPC status codes so service-to-service gateways never guess or lose error semantics across protocols.
- **Applicative validation (`Validated[FieldViolation, T]`):** Input validation (from sibling `D2` `par { ... }` composition) that evaluates every field independently and collects *all* violations in one pass instead of halting at the first `?`.
- **Fail-closed PII firewall (`SafeWireResponse`):** An `opaque` response type (`E0706` outside `std/middleware`) minted solely by `ErrorPiiFirewallMiddleware`. Network writers accept only `SafeWireResponse`, making it a compile-time error to write unscrubbed errors or `Classified[T]` payloads to a socket.
- **Russian-doll middleware & monomorphization:** The C# / ASP.NET Core lifecycle model where each middleware wraps `next(ctx, scope, req)`—running pre-checks, optionally short-circuiting, mutating outbound headers after `next`, and cleaning up on unwind. **Monomorphization** specializes generic middleware chains at compile time into direct nested C calls (`0` per-request heap closures or delegate allocations).
- **Unit of Work (UoW) & Outbox:** Coupling a handler's domain writes and outbound integration events inside one linear database transaction (`PgTx` / `pg_fenced_tx`) that commits on `Ok` and rolls back via `on_unwind` on `Err` or cancellation.

### 1.2 Simplicity Doctrine & Complexity Ratchet Admission Table

Measured against `tools/complexity_ratchet.py` and `tools/layers/complexity_counts.tsv` on base `31a40ea2a` (`reserved_keywords = 30` vs cap `35`, `contextual_words = 13` vs cap `10` frozen debt, `directive_words = 1`, `grammar_productions = 127`, `error_codes = 99` vs cap `120`, `warning_codes = 15` vs cap `40`):

| Slice | Child Sentence (1–2 lines) | 3-Line `.cm` Example | What Boilerplate It Replaces | Explicit Non-Goals | `complexity_ratchet.py` Delta | Removal Plan | Layer Placement |
|---|---|---|---|---|---|---|---|
| **`impl Error` field defaults & `ErrorMeta` (`R-RES-1`)** | Every error type names a stable code; `retryable` and `personal` are `false` unless you say otherwise. | `enum OrderErr { SoldOut, Closed }`<br>`impl Error for OrderErr { code: "E_ORDER" }`<br>`let ok = error_retryable[OrderErr]();` | Eliminates repeating `retryable: false, personal: false` on ~85% of domain enums ([SIMPLICITY_DOCTRINE.md](SIMPLICITY_DOCTRINE.md) §6 cut list) and manual flag copying in `Convert`. | No default/omitted `code`; no implicit `personal: false` on enums holding `Classified[T]`; no runtime type reflection. | **`+0`** keywords, **`+0`** ctx words, **`+0`** grammar rules, **`+0`** E-codes, **`+0`** W-codes. | Mechanically expand `retryable: false, personal: false` on `impl Error` items; inline static metadata constants. | Language **L4** (`R-RES-1`); L0–L3 vocabulary allowlists untouched. |
| **`std/err` (`AppError`, `CauseBuf`, `Problem`, `GrpcSafeStatus`)** | Internal errors gather structured breadcrumbs in scratch paper; callers outside only see safe public problem cards. | `let e = err_from(scope, PgError::Serialization)`<br>`    .context(scope, "checkout.hold")`<br>`    .with_kv_int(scope, "show_id", id);` | Replaces ad-hoc `rest_error_plain` JSON writers, string-concatenated error messages, and per-protocol HTTP vs gRPC status switch tables. | No hidden `throw`, no DWARF stack unwinding, no heap stack-trace capture, no regex PII heuristic scanning. | **`+0`** across all six ratchet counters (`30` kw, `13` ctx, `127` prods, `99` E, `15` W). | Delete `std/err/`; rewrite endpoints to emit `rest_error_plain` and `grpc_ipc_encode_trailers_only` directly. | Language **L4**; stdlib package `layer = 2` (`depends = ["std"]`). |
| **`std/middleware` (5-phase pipeline & `SafeWireResponse`)** | A request passes through nested gates on the way in and the same gates in reverse on the way out; nothing reaches the wire unscrubbed. | `let safe: SafeWireResponse =`<br>`    mw_firewall_execute(app, conn_ctx, req, checkout_chain);`<br>`mw_http1_send(conn, st, lim, safe)?;` | Replaces duplicated per-endpoint accept/deadline/rate-limit/auth/authz/audit/rollback/no-store glue across HTTP/1.1, HTTP/2, SSE, and gRPC servers. | No HKT `F[_]`, no runtime DI service locator, no tracing GC, no dynamic reflection, no bypassing `SafeWireResponse`. | **`+0`** across all six ratchet counters (`unsealed dyn Middleware` in `MW-06` reuses existing `trait`/`dyn` and `E0601`/`E0606`). | Inline phase helpers into per-protocol `serve_conn` loops (`std/httpnet.cm`, `std/grpc_ipc`). | Language **L4**; stdlib package `layer = 5` composing layers `1..4`. |

---

## 2. `impl Error` Ergonomics & Compile-Time Metadata Preservation (`R-RES-1`, `R-RES-3`)

### 2.1 Defaulted `retryable` and `personal` Fields with Fail-Closed `Classified` Taint

On `31a40ea2a`, `prototype/src/parser.rs:340-347` already parses `impl Error for X { ... }` as a flexible `Vec<(String, Lit)>`, while `prototype/src/types.rs:970-995` rejects any `ErrorImpl` that omits `retryable` or `personal`. [SIMPLICITY_DOCTRINE.md](SIMPLICITY_DOCTRINE.md) §6 explicitly schedules this boilerplate for simplification.

**Checker rule update (`R-RES-1`, reusing `E0501`, `+0` new error codes):**
1. **`code: Str` is mandatory** and must be a non-empty ASCII identifier matching `[A-Z][A-Z0-9_]{1,47}` (e.g., `"E_CHECKOUT"`, `"E_PG_WIRE"`). Omitting `code` or passing an empty/malformed literal emits `E0501`.
2. **`retryable: Bool` defaults to `false`** when omitted. Operations are non-retryable unless explicitly opted in, matching `G5` (`Idempotent` retry safety).
3. **`personal: Bool` defaults to `false` only when `X` holds zero `Classified` payloads.** After ADT fields and enum variant payloads are resolved in `build_decl_ck`, `types.rs` checks `ck.holds_classified(&ty)`. If `X` transitively holds `Classified[Int]` or `Classified[Str]` (or an `opaque` type holding one, such as `AuthPrincipal`) and `personal` is omitted or explicitly written `false`, the checker refuses the declaration with `E0501`:
   `error[E0501]: error type 'X' holds a Classified value and must declare 'personal: true' (R-RES-1)`.
4. **Audit transparency:** `caiman-proto --audit` (`prototype/src/audit.rs`) prints all three resolved fields `(code, retryable, personal)` plus `defaulted=retryable,personal` so compliance evidence never depends on implicit state.

```caiman
// Domain error: concise 1-line Error impl; retryable=false, personal=false inferred safely.
enum SeatHoldErr { AlreadyHeld, LimitPerOrder, VenueOffline }
impl Error for SeatHoldErr { code: "E_SEAT_HOLD" }

// Transient infrastructure error: explicit retryable=true.
enum UpstreamTimeout { ReadTimedOut }
impl Error for UpstreamTimeout { code: "E_UPSTREAM_TIMEOUT", retryable: true }

// Subject-carrying error: personal=true required by E0501 because payload holds Classified[Str].
enum SubjectLookupErr { Locked(Classified[Str]), Missing }
impl Error for SubjectLookupErr { code: "E_SUBJECT_LOOKUP", personal: true }
```

### 2.2 Zero-Cost `ErrorMeta` & `Convert[DomainErr, AppError]` Preservation

Today `types.rs:994` records only `ck.error_impls.insert(name)` and drops the three literals. Extending `ck.error_meta: HashMap<String, ErrorMeta>` lets `mono.rs` lower three pure, zero-allocation compile-time intrinsics bounded by `[E: Error]`:

```caiman
pub fn error_code[E: Error](): Str
pub fn error_retryable[E: Error](): Bool
pub fn error_personal[E: Error](): Bool
```

During monomorphization (`mono.rs`), `error_code[SeatHoldErr]()` lowers directly to the immortal static literal `(rt_str){ "E_SEAT_HOLD", 11, NULL }`, and `error_retryable` / `error_personal` lower to C `false` / `true` constants (`0` function calls at `-O2`, `0` runtime type tables).

Using these intrinsics, `std/err` provides a canonical `err_lift[E: Error](sub_code: Str, domain_tag: Int): AppError` helper used inside `impl Convert[DomainErr, AppError] for DomainErr`:

```caiman
impl Convert[SeatHoldErr, AppError] for SeatHoldErr {
    fn convert(self): AppError {
        match self {
            SeatHoldErr::AlreadyHeld =>
                err_lift[SeatHoldErr]("E_SEAT_ALREADY_HELD", 1)
                    .public(ProblemKind::Conflict, "SEAT_ALREADY_HELD", "Selected seat is no longer available."),
            SeatHoldErr::LimitPerOrder =>
                err_lift[SeatHoldErr]("E_SEAT_LIMIT", 2)
                    .public(ProblemKind::Validation, "SEAT_LIMIT_EXCEEDED", "Order exceeds maximum seats per customer."),
            SeatHoldErr::VenueOffline =>
                err_lift[SeatHoldErr]("E_SEAT_VENUE_OFFLINE", 3), // No .public() -> fail-closed 500 Internal on wire!
        }
    }
}
```

**Preservation invariants across `?` (`R-RES-3`):**
- `root_code`: initialized to `sub_code` if non-empty, else `error_code[E]()`; never overwritten by outer `.context(...)` calls.
- `retryable`: initialized to `error_retryable[E]()`; outer layers may narrow `true -> false` via `err_non_retryable(err)` when a retry budget expires, or attach a backoff floor via `err_retry_after_ms(err, ms)`.
- `personal`: **monotonically sticky OR** (`next.personal = prev.personal || added.personal`). No public API in `std/err` can clear `personal` from `true` to `false`.

---

## 3. Arena-Allocated Structured Causal Wrapping (`std/err`)

### 3.1 Avoiding Go's `fmt.Errorf` Heap Soup and Exception Unwinding

Go's `fmt.Errorf("checkout hold seat %d: %w", seatID, err)` performs a heap allocation for the formatted string and another for the wrapper struct at every call frame, losing typed attributes into unstructured text while pressuring the garbage collector under error bursts. Conversely, C++/Java/C# exceptions allocate exception objects plus stack traces and walk DWARF unwind tables (`> 10,000` instructions per throw).

Caiman solves both problems while obeying `R-REG-2` (`E0202`) and `R-REG-3` (`E0203`: no function signature may name an arena `T@a` or take `arena` as a parameter):

1. **`AppError` is a 48-byte self-contained value (`Send`, zero heap pointers, zero `T@a` region tags):**
   It travels in registers/stack slots inside `Result[AppError, T]` across any module, trait, `Registry`, or `dyn Middleware` boundary without violating `E0202`/`E0203`.
2. **`CauseBuf` lives inside `ReqScope` (`512 B` lazy `Bytes` allocated in `arena req`):**
   - On the **`Ok` path** (99%+ of traffic): `CauseBuf` is unawakened (`bytes_len == 0`, `0` arena bytes charged, `0` heap allocations).
   - On the **first `Err` causal push**: `ReqScope` charges a single `512`-byte buffer (`16` fixed `32`-byte `CauseFrame` slots; configurable up to `32` slots = `1,024` bytes) inside `arena req`. Every subsequent `.context(...)` and `.with_kv_*` writes one 32-byte record in place (`O(1)`, `0` global `malloc`, `0` RC headers, `0` drop traversal on arena reset).

### 3.2 Exact Surface Types & Causal Wrapping Signatures (`std/err`)

```caiman
// Closed wire-bijective problem taxonomy (Section 4.1).
enum ProblemKind {
    Validation,
    Unauthenticated,
    Forbidden,
    NotFound,
    Conflict,
    RateLimited,
    PreconditionFailed,
    Timeout,
    Unavailable,
    Internal
}

// Kind of one 32-byte causal breadcrumb stored in ReqScope's CauseBuf.
enum CauseFrameKind {
    ContextOp,   // .context("checkout.hold_seats")
    KvInt,       // .with_kv_int("seat_id", 42)
    KvBool,      // .with_kv_bool("idempotent_replay", true)
    KvCode,      // .with_kv_code("pg_state", "40001") — bounded static/ASCII token, never raw input
    KvMasked     // .with_kv_masked("card_tail", cls_mask_last(pan, 4)) or "[REDACTED]" when personal==true
}

// Read-only decoded view of one 32-byte frame for tests and internal redacting loggers.
struct CauseFrameView {
    kind: CauseFrameKind,
    key_or_op: Str,
    code_val: Str,
    int_val: Int,
    line: Int,
    personal_tainted: Bool
}

// Opaque in std/err/caiman.toml (`opaque = ["AppError", "CauseBuf", "Problem"]`, E0706 outside std/err).
struct AppError {
    root_code: Str,      // Static/immortal origin code, e.g. "E_PG_SERIALIZATION" (24 B rt_str, h == NULL)
    packed_meta: Int,    // Bits: [0..4) ProblemKind, [4] has_public, [5] retryable, [6] personal,
                         //       [7] syntax_err, [8..20) chain_slot, [20..26) frame_start,
                         //       [26..32) frame_count, [32..38) frame_dropped, [38..62) retry_after_ms
    domain_tag: Int,     // Numeric sub-code (e.g. SQLSTATE 40001, decode offset, HTTP upstream status) (8 B)
    public_slot: Int     // 0 = fail-closed Internal; >=1 = index into static descriptor or CauseBuf public table (8 B)
}
impl Error for AppError { code: "E_APP", retryable: false, personal: false }
```

**Causal construction, wrapping, and typed inspection functions (`std/err/err.cm`):**

```caiman
// Construct from any domain error preserving (code, retryable, personal) via compile-time ErrorMeta.
pub fn err_new[E: Error](e: borrow E, domain_tag: Int): AppError
pub fn err_lift[E: Error](sub_code: Str, domain_tag: Int): AppError

// Push 32-byte CauseFrame records into ReqScope's arena-backed CauseBuf (0 global malloc).
pub fn err_context(buf: var CauseBuf, err: AppError, op: Str, line: Int): AppError
pub fn err_with_kv_int(buf: var CauseBuf, err: AppError, key: Str, val: Int): AppError
pub fn err_with_kv_bool(buf: var CauseBuf, err: AppError, key: Str, val: Bool): AppError
pub fn err_with_kv_code(buf: var CauseBuf, err: AppError, key: Str, ascii_code: Str): AppError
pub fn err_with_kv_masked(buf: var CauseBuf, err: AppError, key: Str, masked_tail: Str): AppError

// Result-level combinator so `?` pipelines wrap in one line without binding a temporary error variable.
pub fn res_context[T](buf: var CauseBuf, r: Result[AppError, T], op: Str, line: Int): Result[AppError, T]

// Public wire opt-in & policy modifiers (fail-closed Internal if err_public is never called).
pub fn err_public(buf: var CauseBuf, err: AppError, kind: ProblemKind, public_code: Str, safe_msg: Str): AppError
pub fn err_public_static(err: AppError, kind: ProblemKind, static_desc_id: Int): AppError
pub fn err_taint_personal(err: AppError): AppError
pub fn err_non_retryable(err: AppError): AppError
pub fn err_retry_after_ms(err: AppError, backoff_ms: Int): AppError

// Typed O(1) / O(depth <= 16) inspection (Go errors.Is / errors.As equivalent; 0 heap reflection, 0 string parsing).
pub fn err_root_code(err: borrow AppError): Str
pub fn err_is_code(err: borrow AppError, want_code: Str): Bool
pub fn err_chain_has_code(buf: borrow CauseBuf, err: borrow AppError, want_code: Str): Bool
pub fn err_kind(err: borrow AppError): ProblemKind
pub fn err_is_retryable(err: borrow AppError): Bool
pub fn err_is_personal(err: borrow AppError): Bool
pub fn err_retry_after(err: borrow AppError): Int
pub fn err_domain_tag(err: borrow AppError): Int
pub fn err_frame_count(err: borrow AppError): Int
pub fn err_frame_at(buf: borrow CauseBuf, err: borrow AppError, idx: Int): Option[CauseFrameView]
```

**Why raw `with_kv_str(key, arbitrary_str)` is intentionally absent:**
Allowing arbitrary unvalidated `Str` values in `CauseFrame` is the #1 vector for accidental PII leakage into internal logs (for example, `with_kv_str("email", raw_email)` on a string before `classify` ran). Instead, `CauseFrame` accepts `Int`, `Bool`, `KvCode` (validated `[A-Za-z0-9._:-]{1,24}`, rejecting spaces, `@`, quotes, and payloads), or `KvMasked` (validated to start with `"****"` as emitted by `cls_mask_full` / `cls_mask_last` in `std/classified.cm`). Passing `Classified[Str]` or `Classified[Int]` to *any* `err_with_kv_*` function is a **compile-time `E1401` type error**.

---

## 4. Separation of Internal `CauseChain` and Public Wire `Problem`

### 4.1 Closed `ProblemKind` Bijective HTTP & gRPC Mapping Table

Every wire error produced by Caiman maps through the closed 10-variant `ProblemKind` enum. Adding a variant to `ProblemKind` without updating both `problem_http_status` and `problem_grpc_status` fails compilation with `E1407` (non-exhaustive `match`).

| `ProblemKind` Variant | Canonical HTTP Status | RFC 9457 `type` URN Suffix & `title` | Canonical gRPC `GrpcStatus` (`std/grpc_ipc`) | Retry Default | Reverse Ingress Map (HTTP / gRPC -> `ProblemKind`) |
|---|---:|---|---|---|---|
| `Validation` | **`422`** (`400` if `syntax_err`) | `:validation` — `"Unprocessable Content"` (`"Bad Request"` on `400`) | `INVALID_ARGUMENT` (`3`) | `false` | HTTP `400, 413, 414, 415, 422, 431` / gRPC `3, 11` |
| `Unauthenticated` | **`401`** | `:unauthenticated` — `"Unauthorized"` | `UNAUTHENTICATED` (`16`) | `false` | HTTP `401` / gRPC `16` |
| `Forbidden` | **`403`** | `:forbidden` — `"Forbidden"` | `PERMISSION_DENIED` (`7`) | `false` | HTTP `403` / gRPC `7` |
| `NotFound` | **`404`** (`405` carries `Allow` header at router) | `:not-found` — `"Not Found"` | `NOT_FOUND` (`5`) | `false` | HTTP `404` / gRPC `5` |
| `Conflict` | **`409`** | `:conflict` — `"Conflict"` | `ALREADY_EXISTS` (`6`) (`ABORTED` `10` if `retryable`) | `false` (`true` on `10`) | HTTP `409` / gRPC `6, 10` |
| `RateLimited` | **`429`** | `:rate-limited` — `"Too Many Requests"` | `RESOURCE_EXHAUSTED` (`8`) | `true` | HTTP `429` / gRPC `8` |
| `PreconditionFailed` | **`412`** | `:precondition-failed` — `"Precondition Failed"` | `FAILED_PRECONDITION` (`9`) | `false` | HTTP `412, 428` / gRPC `9` |
| `Timeout` | **`504`** (`408` on client read stall) | `:timeout` — `"Gateway Timeout"` | `DEADLINE_EXCEEDED` (`4`) | `true` | HTTP `408, 504` / gRPC `4` |
| `Unavailable` | **`503`** | `:unavailable` — `"Service Unavailable"` | `UNAVAILABLE` (`14`) | `true` | HTTP `502, 503` / gRPC `14` |
| `Internal` | **`500`** | `:internal` — `"Internal Server Error"` | `INTERNAL` (`13`) | `false` | All other HTTP `4xx/5xx` / gRPC `1, 2, 12, 13, 15` |

### 4.2 Applicative `Validated[FieldViolation, T]` (`D2`) -> `Problem.field_errors`

When a request payload fails multi-field validation in Phase 3 (`par { ... }` applicative `Validated` from sibling `D2`, or table-driven `std/jsondecode` schema validation from [HTTP_REST_DESIGN.md](HTTP_REST_DESIGN.md) §7), all violations accumulate without short-circuiting on the first field:

```caiman
// Value-free field violation: holds field path, machine code, and safe human rule text ONLY.
// Deliberately contains NO offending input slot, so secret/Classified inputs can never be echoed.
struct FieldViolation {
    field: Str,    // e.g. "items[2].quantity" or "payment.card_pan" (<= 64 ASCII bytes)
    code: Str,     // e.g. "OUT_OF_RANGE", "REQUIRED", "LUHN_INVALID" (<= 32 ASCII bytes)
    message: Str   // e.g. "must be between 1 and 8" (<= 128 UTF-8 bytes)
}

enum Validated[E, T] {
    Valid(T),
    Invalid(Vec[E])
}

// Public wire Problem representation (opaque in std/err; constructed ONLY by err_to_problem_firewall).
struct Problem {
    kind: ProblemKind,
    http_status: Int,
    grpc_code: Int,
    type_uri: Str,
    title: Str,
    detail: Str,
    instance: Str,
    public_code: Str,
    trace_id_hex: Str,
    retryable: Bool,
    retry_after_sec: Int,
    field_errors: Vec[FieldViolation],
    truncated_fields: Int
}

pub fn err_from_violations(buf: var CauseBuf, violations: borrow Vec[FieldViolation]): AppError
pub fn problem_from_rest_decode(buf: var CauseBuf, decode_code: Int, field_name: Str, byte_off: Int): AppError
pub fn problem_encode_json(out: var Bytes, p: borrow Problem): Bool
pub fn problem_encode_grpc(out_trailers: var Bytes, p: borrow Problem): GrpcSafeStatus
pub fn problem_encode_sse_terminal(out: var Bytes, p: borrow Problem): Bool
```

**Wire discipline for `field_errors`:**
- Capped at `MAX_PROBLEM_FIELDS = 32` entries (`<= 4,096` bytes total encoded JSON body). Excess violations increment `truncated_fields` without growing memory.
- For unknown JSON keys (`DecodeCode::Unknown` in `std/rest.cm`), `field` is emitted as `"_unknown_key"` rather than echoing the attacker/client's raw key string (which could itself contain pasted secret text, preserving lane 334's [HTTP_REST_DESIGN.md](HTTP_REST_DESIGN.md) §11 invariant).
- `problem_encode_json` writes deterministic key order (`type`, `title`, `status`, `detail`, `instance`, `code`, `trace_id`, `retryable`, optional `retry_after_sec`, optional `field_errors`) via `js_w_*` (`std/json.cm`), escaping control bytes and invalid UTF-8 sequences to `U+FFFD`.

### 4.3 Fail-Closed PII & Internal-Detail Firewall Rules

`err_to_problem_firewall(buf: borrow CauseBuf, err: borrow AppError, trace_id_hex: Str, instance_path: Str): Problem` is the single translation gate from internal `AppError` to external `Problem`:

1. **Unopted Errors Default to `500 Internal`:** If `has_public == false` (no `.public(...)` call occurred), the output is unconditionally `ProblemKind::Internal`, HTTP `500`, gRPC `13 (INTERNAL)`, `public_code: "INTERNAL_ERROR"`, `detail: "An internal error occurred."`, `retryable: false`, and `field_errors: []`. `root_code`, `domain_tag`, SQLSTATEs, file paths, and `CauseFrame` operations are withheld.
2. **`personal: true` Taint Scrubs Dynamic Public Detail:** If `err_is_personal(err) == true`, even when an earlier layer called `.public(kind, public_code, custom_detail)`, the firewall replaces `custom_detail` with the static canonical message for `kind` and drops any `CauseFrame`-derived fields, keeping only schema-level value-free `FieldViolation` items and `trace_id_hex`.
3. **Compile-Time `Classified[T]` Refusal (`E0406`, `E1401`, `E1002`):** `Classified[Str]` and `Classified[Int]` have no conversion to `Str` or `Bytes`. Any attempt to place a `Classified` value into `FieldViolation`, `err_public`, `problem_encode_json`, `obs_f_str`, or `apm_span_tag_str` fails compilation with `E1401`; passing a struct holding `Classified` to `log`/`print` fails with `E0406` and to `disk_write` fails with `E1002` ([CLASSIFIED_DESIGN.md](CLASSIFIED_DESIGN.md) §6a).
4. **Internal Log & APM Redaction + Audited Reveal:** When `ErrorPiiFirewallMiddleware` writes the internal `std/obs` JSON error line and `std/apm` span tags:
   - Only `trace_id`, `http_status`, `grpc_code`, `root_code`, `public_code`, `retryable`, `personal`, and bounded `CauseFrame` breadcrumbs are emitted.
   - Any `CauseFrame` captured after `personal` became `true` emits `"[REDACTED]"` for its attribute slot.
   - Raw sensitive backend diagnostics (such as `std/postgres` server `ErrorResponse` `M` text via `pg_error_text_into`, [STD_POSTGRES.md](../spec/STD_POSTGRES.md) §2) remain sealed behind `classify(...)` and can be read **only** through `cls_reveal_str(c, audit_ch, principal_id, kind, object_id, reason_code)` (`std/classified.cm`), which synchronously sends a `RevealEntry` via `__cls_audit_send` before releasing the plaintext and returns `Err(AuditFail::Refused)` if the audit channel is full or configured with a dropping policy.

---

## 5. Unified Lifecycle Middleware Pipeline (`std/middleware`)

### 5.1 Russian-Doll Composition Without CLR/JVM Heap Allocations

Enterprise frameworks such as ASP.NET Core (`IMiddleware` / `RequestDelegate`) give architects one composable model for cross-cutting concerns: code before `next` inspects or enriches request state, early `return` short-circuits downstream work, code after `next` mutates headers or intercepts failures, and scoped disposal cleans up resources on exit. In C#, Go, and TypeScript, however, each middleware layer typically allocates closure delegates, async continuation state machines, and boxed `HttpContext.Items` dictionaries on a garbage-collected heap.

`std/middleware` delivers the exact Russian-doll execution model across **HTTP/1.1 (`std/http`), HTTP/2 (`std/h2`), SSE (`std/sse`), and gRPC (`std/grpc_ipc`)** with:
- **`0` closures or delegate allocations per request** (compiled via trait-bounded generic monomorphization + `Registry` route dispatch into direct nested C calls);
- **`0` stringly-typed `Items["user"]` dictionaries** (`ReqScope` holds statically typed slots populated by Phase 2 middlewares and checked by Phase 3/4 signatures);
- **Compile-time `SafeWireResponse` witness enforcement** ensuring no transport writer can bypass `ErrorPiiFirewallMiddleware`.

### 5.2 Transport-Unified Request, Scope & `SafeWireResponse` Types

```caiman
enum ProtocolKind { Http1, Http2, Sse, Grpc }

// Immutable per-request cancellation, deadline & trace envelope (from sibling D1 + std/apm).
struct Context {
    trace_hi: Int,
    trace_lo: Int,
    parent_span_id: Int,
    span_handle: Int,
    trace_flags: Int,
    start_mono_ns: Int,
    deadline_mono_ms: Int,
    cancel_slot: Int
}

// Per-request typed scope owned by Phase 2 (`arena req budget N` + D2 @wire scoped/lazy slots).
// Listed in `opaque = ["SafeWireResponse", "ReqScope"]` in std/middleware/caiman.toml (`E0706`).
unique type ReqScope {
    proto: ProtocolKind,
    arena_budget_bytes: Int,
    touched_sensitive: Bool,         // Set monotonically true whenever Principal, Capability, or Classified touches scope
    cause_buf: CauseBuf,             // Lazy 512 B arena-backed CauseFrame buffer (0 B on Ok requests)
    principal: Option[AuthPrincipal],// Populated by AuthnMiddleware (std/auth)
    capability: Option[Capability],  // Populated by AuthzMiddleware (std/authz)
    tenant_digest: Bytes,            // 32-byte constant-time tenant RLS binding
    idem_key: Bytes,                 // Validated Idempotency-Key (0..128 B)
    antifraud_score_ppm: Int         // Populated by AntifraudMiddleware (-1 if not run)
}

// Zero-copy view over the connection's reusable read window + protocol metadata.
unique type WireRequest {
    proto: ProtocolKind,
    method_code: Int,                // std/http method code (POST=3 for gRPC)
    route_key: Int,                  // Sealed route enum tag for O(1) Registry dispatch
    path: Bytes,                     // Validated origin-form path or `:path` (`/pkg.Svc/Method`)
    raw_headers: Bytes,              // Packed header offset table over connection parser state
    body: Bytes,                     // Bounded request payload slice (<= max_body)
    peer_cert_sha256: Bytes,         // 32 B mTLS peer thumbprint (empty when plaintext loopback)
    last_event_id: Int               // Extracted Last-Event-ID for SSE (-1 when absent)
}

enum ResponseBodyKind { UnaryBytes, SseStream(Int), GrpcUnaryBytes, GrpcTrailersOnly }

unique type WireResponse {
    http_status: Int,
    grpc_status: Int,
    flags: Int,                      // Bit 0: NO_STORE, Bit 1: CLOSE_CONN, Bit 2: HSTS, Bit 3: HAS_RETRY_AFTER
    retry_after_sec: Int,
    headers_buf: Bytes,              // Validated CR/LF/NUL-free extra headers
    body_kind: ResponseBodyKind,
    body: Bytes
}

// COMPILE-TIME FIREWALL WITNESS (`opaque` in std/middleware/caiman.toml -> E0706 outside std/middleware).
// Constructed ONLY by `mw_firewall_execute`. Consumed by value (`E0102` on double-send) by transport writers.
unique type SafeWireResponse {
    inner: WireResponse,
    firewall_epoch: Int
}
```

**Transport responder signatures (the only wire exit points):**

```caiman
pub fn mw_http1_send(c: borrow Conn, st: borrow Bytes, lim: var Bytes, resp: SafeWireResponse): Result[IoError, Unit] with Net, Clock, Suspend
pub fn mw_h2_send(stream_id: Int, h2_conn: var Bytes, c: borrow Conn, resp: SafeWireResponse, write_ms: Int): Result[IoError, Unit] with Net, Clock, Suspend
pub fn mw_sse_begin(c: borrow Conn, hub: borrow SseHub, resp: SafeWireResponse, write_ms: Int): Result[SseError, Unit] with Net, Clock, Suspend
pub fn mw_grpc_send(stream_id: Int, h2_conn: var Bytes, c: borrow Conn, apm_rec: borrow Bytes, resp: SafeWireResponse, write_ms: Int): Result[GrpcError, Unit] with Net, Clock, Suspend
```

Because `SafeWireResponse` is `opaque` (`E0706`) and `unique` (`E0102`), no route handler returning `WireResponse` or `Result[AppError, WireResponse]` can write directly to `mw_http1_send`, `mw_h2_send`, `mw_sse_begin`, or `mw_grpc_send` (`E1401`), nor can an application forge `SafeWireResponse { ... }` (`E0706`). Every byte reaching the network transport has provably passed through `ErrorPiiFirewallMiddleware` and Phase 5 outbound header enforcement.

### 5.3 Static Monomorphized `MwStep` Chains + Optional `dyn Middleware` Plugins

Because Caiman v1 has no heap closures and `struct` declarations take no type parameters on `31a40ea2a` ([CLASSIFIED_DESIGN.md](CLASSIFIED_DESIGN.md) §1), `std/middleware` composes pipelines through **monomorphized trait-bounded generic step functions** paired with **`Registry[Int, fn(...)]` endpoint tables** (`R-TRT-11`, [ERROR_CODES.md](../spec/ERROR_CODES.md) line 71) and `@wire` (`D2`) code generation:

```caiman
// Static middleware continuation trait (monomorphized by `mono.rs` into direct C calls).
trait MwStep {
    fn step(
        borrow self,
        app: borrow AppEdgeDeps,
        ctx: borrow Context,
        scope: var ReqScope,
        req: var WireRequest
    ): Result[AppError, WireResponse] with Net, Disk, Clock, Rand, Suspend,
        Foreign[ApmClock], Foreign[Crypto], Foreign[CryptoExt], Foreign[Auth];
}

// Pure dual-engine twin for `--seed` deterministic simulation (`0` Net / `0` Foreign effects).
trait PureMwStep {
    fn step_pure(
        borrow self,
        sim: var SimAppDeps,
        ctx: borrow Context,
        scope: var ReqScope,
        req: var WireRequest
    ): Result[AppError, WireResponse] with Clock, Suspend;
}

// Endpoint dispatch table (`mono.rs` lowers `ENDPOINTS.call(route_key, ...)` to a direct tag switch `ENDPOINTS$call`).
registry ENDPOINTS: Registry[Int, fn(borrow AppEdgeDeps, borrow Context, var ReqScope, var WireRequest): Result[AppError, WireResponse]
    with Net, Disk, Clock, Rand, Suspend, Foreign[ApmClock], Foreign[Crypto], Foreign[CryptoExt], Foreign[Auth]] {
    1 => ep_health_get,
    2 => ep_checkout_hold_post,
    3 => ep_orders_stream_sse,
    4 => ep_grpc_ledger_transfer,
};

// Generic Russian-doll middleware step: `mono.rs` specializes `[Next: MwStep]` into a direct call!
pub fn mw_rate_limit_step[Next: MwStep](
    limiter: var RateLimiter,
    next: borrow Next,
    app: borrow AppEdgeDeps,
    ctx: borrow Context,
    scope: var ReqScope,
    req: var WireRequest
): Result[AppError, WireResponse] with Net, Disk, Clock, Rand, Suspend,
    Foreign[ApmClock], Foreign[Crypto], Foreign[CryptoExt], Foreign[Auth]
{
    let now_ns = apm_now_ns();
    match gcra_check_slice_at(limiter, req.peer_cert_sha256, now_ns) {
        Ok(RateDecision::Allowed(_)) => next.step(app, ctx, scope, req),
        Ok(RateDecision::Limited(wait_ns)) => {
            let wait_ms = (wait_ns + 999_999) / 1_000_000;
            let e = err_lift[ResilienceErr]("E_GCRA_LIMITED", 429)
                .retry_after_ms(wait_ms);
            Err(err_public(scope.cause_buf, e, ProblemKind::RateLimited,
                "RATE_LIMITED", "Too many requests; retry after backoff."))
        },
        Err(re) => Err(err_new(re, 503)),
    }
}
```

**Optional `dyn Middleware` (`unsealed dyn Trait`) for runtime-configured plugin chains (`MW-06`):**
When an enterprise gateway loads an operator-configured list of optional inspection plugins at startup (for example, tenant-specific header normalizers or shadow audit mirrors), `std/middleware` provides an object-safe `trait DynMiddleware` (`R-TRT-6`, no `Self` in return or non-receiver parameters, no generic methods):

```caiman
// Unsealed trait (Stage S5 fat-pointer vtable `{ data_ptr, vtbl_ptr }`, 16 B, `!Send` E0403 per shard).
trait DynMiddleware {
    fn before(borrow self, ctx: borrow Context, scope: var ReqScope, req: var WireRequest): Result[AppError, Option[WireResponse]] with Clock, Suspend;
    fn after(borrow self, ctx: borrow Context, scope: var ReqScope, resp: var WireResponse): Unit with Clock;
}
```

Plugin chains allocate **once at `AppScope` startup** (`Vec` / fixed array of up to `16` `dyn DynMiddleware` slots per shard). Per-request execution iterates forward `0..k` for `before` (stopping early on `Err` or `Some(short_circuit_resp)`) and backward `k-1..=0` (LIFO) for `after`, performing **`0` per-request heap allocations**. Within closed-world application packages where all plugins are known statically, `mono.rs` devirtualizes sealed pipelines into tag switches or direct calls (`AGENTS.md` Core Identity Feature #3).

---

## 6. Exact 5-Phase Request Lifecycle Coupled to `Context` (`D1`) and `@wire` Scopes (`D2`)

```mermaid
flowchart TD
    In["Inbound Frame (HTTP/1.1, HTTP/2, SSE, gRPC)"] --> P1A["Phase 1a: Edge Bulkhead (AppScope, < 1 us, 0 Arena/DB)"]
    P1A -- "Full (Overloaded)" --> Shed["Static 503 SafeWireResponse + Retry-After"]
    P1A -- "Permit Acquired" --> P1B["Phase 1b: Context + W3C traceparent + Deadline + ErrorPiiFirewall"]
    P1B --> P2A["Phase 2a: Open ReqScope (arena req budget N + Child CancelToken)"]
    P2A --> P2B["Phase 2b: Zero-Alloc GCRA Rate Limiter (std/resilience)"]
    P2B -- "Limited (429)" --> FW["Phase 1 Firewall: AppError -> Scrubbed Problem / GrpcSafeStatus"]
    P2B -- "Allowed" --> P2C["Phase 2c: AuthN (std/auth PASETO/JWT/mTLS -> Principal, touched_sensitive=true)"]
    P2C -- "401 Unauthenticated" --> FW
    P2C -- "Verified" --> P2D["Phase 2d: Capability AuthZ + Tenant RLS + CAIMAUD1 AuditSink (std/authz)"]
    P2D -- "403 / 503 AuditUnavailable" --> FW
    P2D -- "Capability Witness Minted" --> P3["Phase 3: Route Filters (Antifraud < 200 us, Idempotency, Schema + par Validated)"]
    P3 -- "422 field_errors / 409 / 403" --> FW
    P3 -- "Valid Command/Query" --> P4["Phase 4: Lazy Pooled UoW (PgTx / Outbox) + Domain Handler (borrow Capability)"]
    P4 -- "Ok(Resp)" --> Commit["Atomic UoW + Outbox COMMIT"]
    P4 -- "Err(AppError) or Cancel" --> Rollback["on_unwind Deterministic ROLLBACK"]
    Rollback --> FW
    Commit --> P5["Phase 5: Outbound Headers (no-store, HSTS, Retry-After) + APM/obs + LIFO Close + O(1) Arena Reset"]
    FW --> P5
    P5 --> Out["Transport Send (SafeWireResponse ONLY)"]
```

### 6.1 Phase-by-Phase Execution Contract

#### Phase 1 — Pre-Scope Edge (`AppScope` only, target `< 1 us` `(unverified)`, `0` DB / `0` `ReqScope` arena cost)
1. **Concurrency & Connection Bulkhead (`std/resilience/bulkhead.cm`):** `bulkhead_try_acquire(app.edge_bulkhead)` executes in `0` allocations and `0` syscalls. If saturated, Phase 1 immediately returns a pre-baked static `SafeWireResponse` (`503 Service Unavailable` / gRPC `UNAVAILABLE` + `Retry-After: 1`) and increments `caiman_mw_shed_total`, protecting in-flight riverflows from memory exhaustion ([FAILURE_MODEL.md](FAILURE_MODEL.md) category 17).
2. **`Context` + W3C `traceparent` + Deadline Extraction (`D1` + `std/apm`):**
   - Extracts `traceparent` via `apm_parse_traceparent` (`00-<32hex>-<16hex>-<2hex>`, rejecting version `ff` and all-zero IDs per [STD_APM.md](../spec/STD_APM.md) §4) or mints a fresh trace correlation ID via `obs_rid_next`, starting the root span in `app.apm_recorder` (`0` heap allocs).
   - Computes `deadline_mono_ms = now_mono_ms + min(route_max_timeout_ms, wire_timeout_ms)` (parsing `grpc-timeout` via `grpc_parse_timeout_ns` on gRPC or `Request-Timeout` on HTTP). If already expired (`<= now_mono_ms`), short-circuits immediately with `ProblemKind::Timeout` (`504` / `DEADLINE_EXCEEDED`).
3. **`ErrorPiiFirewallMiddleware` (`mw_firewall_execute`):**
   - Encloses Phases 2 through 5. It is the **sole constructor** of `SafeWireResponse`.
   - Any `Err(app_err)` returning from Phases 2, 3, or 4 is passed through `err_to_problem_firewall` (Section 4.3), logged once with `[REDACTED]` enforcement on `personal: true` frames, and encoded into `WireResponse` (`application/problem+json`, `GrpcSafeStatus` trailers, or SSE terminal `problem` event) before entering Phase 5 outbound header sealing.

#### Phase 2 — Open `ReqScope` (`arena req budget N` + Child `CancelToken` + Edge Security)
1. **Open `ReqScope`:** Enters `arena req budget N` (`65,536` bytes default; configurable per route group; exceeding `N` triggers deterministic arena budget failure rather than unbounded heap growth, `runtime/rt_arena.h:108`) and links a child `CancelToken` (`D1`) to client socket EOF / HTTP/2 `RST_STREAM` and `ctx.deadline_mono_ms`.
2. **Zero-Allocation GCRA Rate Limiter (`std/resilience/gcra.cm`):** Checks per-tenant or per-client key via `gcra_check_slice_at` (`34 B/entry` pre-allocated SwissTable v2, `0` steady-state heap allocations). Rejects bursts with `ProblemKind::RateLimited` (`429` / `RESOURCE_EXHAUSTED`) and ceiling-seconds `Retry-After`.
3. **Authentication (`std/auth`):** On protected routes, verifies PASETO `v4.local` / `v4.public`, hardened JWT (`jwt_verify_with_kid` + `O(1)` `ReplayRing` + decoupled `JwksClient` owner lookup with `0` head-of-line IdP blocking, [STD_AUTH.md](../spec/STD_AUTH.md) §§2–4), and optional RFC 8705 `cnf.x5t#S256` mTLS certificate binding against `req.peer_cert_sha256`. Stores `AuthPrincipal` (`sub: Classified[Str]`) in `scope.principal` and **latches `scope.touched_sensitive = true`**.
4. **Capability Authorization & Tenant RLS (`std/authz`):** Calls `authz_authorize_with_deadline` enforcing dual-clock freshness (`wall_clock_ms` and `monotonic_ms`), live `SubjectRegistry` / `PolicyStore` epochs, flattened 64x64 RBAC, fail-closed ABAC, constant-time tenant isolation (`ct_equal`), and synchronous `CAIMAUD1` `AuditSink` SHA-256 persistence ([STD_AUTHZ.md](../spec/STD_AUTHZ.md) §§2–3). Stores `opaque Capability` and 32-byte `tenant_digest` (`TenantRls`) in `ReqScope`. If `AuditSink` fails or times out, fails closed (`503` / `UNAVAILABLE`) and mints zero `Capability`.

#### Phase 3 — Route-Group & Endpoint Filters
1. **`AntifraudMiddleware` (route groups such as `/v1/checkout/*`):** Evaluates `std/mlscore` / `std/rules` (or `std/mlnn` quantized int8 ranker) in `< 200 us` `(unverified)` inside `arena req` (`0` GC, `0` `@foreign` network calls). Scores above the active rule threshold short-circuit with `ProblemKind::Forbidden` (`"RISK_DECLINED"`) and append shadow-mode telemetry (`std/rules.cm`).
2. **`IdempotencyMiddleware` (mutating HTTP `POST`/`PATCH`/`DELETE` and mutating unary gRPC):** Validates `Idempotency-Key` (`1..128` ASCII `[A-Za-z0-9._-]` bytes; missing -> `422` `ProblemKind::Validation`) and computes a 32-byte request-body SHA-256 digest (`std/crypto`) stored in `ReqScope` so Phase 4 detects key reuse with a mutated payload (`409` `ProblemKind::Conflict`).
3. **Schema Decode & Applicative Validation (`std/jsondecode` / `std/grpc_ipc` + `D2` `Validated[FieldViolation, T]`):**
   - Enforces `Content-Type` and `max_body` (`413` / `RESOURCE_EXHAUSTED` before reading oversized streams; `proto3` nesting depth `<= 64`, [STD_GRPC_IPC.md](../spec/STD_GRPC_IPC.md) §2).
   - Wraps fields listed in manifest `classified_fields` via `classify(...)` (`E1401` if unwrapped, [CLASSIFIED_DESIGN.md](CLASSIFIED_DESIGN.md) D7) and latches `scope.touched_sensitive = true`.
   - Runs `par { ... }` applicative validators; on `Validated::Invalid(violations)`, short-circuits with `422` `Problem.field_errors` (`0` raw values echoed, `0` database pool checkouts).

#### Phase 4 — Unit-of-Work & DDD Handler (`Scoped` + `Pooled` + `Lazy[T]` from `D2`)
1. **Lazy Pool Checkout:** `Lazy[Pooled[PgConn]]` checks out a connection from the shard pool **only** when Phase 4 begins and the handler touches persistence. Requests rejected in Phases 1–3 consume `0` database connections.
2. **Fenced / Transactional UoW & Tenant RLS:** Enters linear `with tx = pg_begin_tls(conn, rem_ms)?` (or `pg_fenced_tx_tls` using `scope.idem_key` + `std/lease` fencing epoch, [STD_POSTGRES.md](../spec/STD_POSTGRES.md) §§4–5), binds `TenantRls` (`SET LOCAL app.tenant_digest` / `$1` tenant parameter), and calls the domain handler passing `cap: borrow Capability` (`authz_require` boundary re-check).
3. **Commit vs Automatic `on_unwind` Rollback:**
   - On `Ok(result)`: writes aggregate changes and `std/cqrs_pg` transactional outbox records in the same `PgTx`, calls `pg_commit_tls`, and serializes `WireResponse`.
   - On `Err(app_err)` or riverflow cancellation (`Context` deadline / client disconnect at any `Suspend` checkpoint): `PgTx`'s linear scope exit / `on_unwind(self) deadline 5000` executes deterministic `ROLLBACK` (plus best-effort PostgreSQL `CancelRequest` on timeout) before returning control to the firewall.

#### Phase 5 — Outbound (`after next`) & Deterministic LIFO Teardown
1. **Mandatory Security & Cache Headers (`after next`):**
   - **Automatic `Cache-Control: no-store`:** Whenever `scope.touched_sensitive == true` (`AuthPrincipal`, `Capability`, or any `Classified[T]` field touched the scope), Phase 5 unconditionally sets `Cache-Control: no-store`, `Pragma: no-cache`, and `Vary: Authorization` on HTTP/SSE responses (overwriting any permissive downstream `Cache-Control` header on both `2xx` and `4xx/5xx` responses).
   - Injects `Strict-Transport-Security: max-age=63072000; includeSubDomains`, `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `x-trace-id`, and `Retry-After` (when `err_is_retryable` is `true`).
   - All header writes go through `http_w_header` (`std/http.cm`), which rejects `\r`, `\n`, and `\0` (`false`, zero header-injection surface).
2. **Observability & Audit Completion:**
   - Closes the `std/apm` span (`apm_span_end`), recording nanosecond monotonic duration, user/sys CPU deltas, and `runtime_stat(0..6)` allocation/live-byte deltas (`std/apm/apm.cm`).
   - Emits non-blocking packed metric updates via `obs_send` (`Fail` channel, counting lost updates via `caiman_obs_lost_updates_total` rather than stalling responses under overload, [STD_OBS.md](../spec/STD_OBS.md) §6).
3. **Deterministic LIFO Resource Close & `O(1)` Arena Reset:**
   - Awakened scoped resources close in strict **last-in, first-out (LIFO)** order:
     `(1) PgTx (if uncommitted) -> (2) Pooled[PgConn] return/retire -> (3) ProbePermit / ConcurrencyPermit -> (4) Child CancelToken`.
   - `arena req budget N` exits: `rt_arena_free` runs inline block drops and frees all request arena slabs (`CauseBuf`, decoded request/response scratch buffers) in `O(slabs)` (`1` slab in the common case), poisoning retired memory under `RT_ARENA_GUARD` / ASan (`runtime/rt_arena.h:66-73`).
   - Phase 1 releases the edge `BulkheadPermit`, seals `SafeWireResponse`, and hands it to `mw_http1_send` / `mw_h2_send` / `mw_sse_begin` / `mw_grpc_send`.

---

## 7. C11 Memory / ABI Layout & Lowered Monomorphized Code

### 7.1 Exact C11 Struct Layouts (`aarch64` & `x86_64` LP64 / Windows LLP64)

In `runtime/rt_types.h:23-24`, `rt_str` is `{ const char* p; size_t n; rt_hdr* h; }` (**24 bytes** on 64-bit targets; `h == NULL` for static literals, incurring zero atomic/non-atomic refcount operations on copy or drop), and `rt_bytes` is `{ uint8_t* p; int64_t n; }` (**16 bytes**).

```c
/* 1. Fixed 32-byte causal breadcrumb stored inside ReqScope's 512 B arena CauseBuf (0 rt_hdr pointers). */
typedef struct cm_cause_frame {
    const char* key_or_op_p;   /*  0..8 : immortal static literal pointer (op name or kv key) */
    uint32_t    key_or_op_n;   /*  8..12: byte length (<= 64) */
    uint16_t    line;          /* 12..14: source line (saturates at 65535) */
    uint8_t     kind;          /* 14..15: 0=ContextOp, 1=KvInt, 2=KvBool, 3=KvCode, 4=KvMasked */
    uint8_t     flags;         /* 15..16: bit 0=retryable, bit 1=personal_tainted */
    int64_t     scalar_or_off; /* 16..24: int64 value (KvInt/KvBool) or packed (len<<32 | inline_off) */
    char        inline_tok[8]; /* 24..32: inline <=8 B ASCII code / "****1234" tail (or "[REDACT]") */
} cm_cause_frame;
_Static_assert(sizeof(cm_cause_frame) == 32, "cm_cause_frame must be exactly 32 bytes");
_Static_assert(_Alignof(cm_cause_frame) == 8, "cm_cause_frame must be 8-byte aligned");

/* 2. 48-byte value-type AppError (travels by value in Result[AppError, T]; 0 heap allocs, 0 region tags). */
typedef struct cm_app_error {
    rt_str   root_code;        /*  0..24: static/immortal error code (root_code.h == NULL -> O(1) trivial copy) */
    int64_t  packed_meta;      /* 24..32: ProblemKind, has_public, retryable, personal, frame range, backoff_ms */
    int64_t  domain_tag;       /* 32..40: typed numeric sub-code (SQLSTATE, offset, upstream status) */
    int64_t  public_slot;      /* 40..48: 0 = fail-closed 500 Internal; >=1 = CauseBuf/static public descriptor */
} cm_app_error;
_Static_assert(sizeof(cm_app_error) == 48, "cm_app_error must be exactly 48 bytes");

/* 3. Result[AppError, WireResponse] tagged union emitted by cgen_mir.rs (tag + max(48, sizeof(WireResponse))). */
typedef struct cm_res_AppError_WireResponse {
    uint8_t tag;               /* 0 = Err(cm_app_error), 1 = Ok(cm_wire_response) */
    uint8_t _pad[7];
    union {
        cm_app_error     err;
        cm_wire_response ok;
    } u;
} cm_res_AppError_WireResponse;

/* 4. Optional Stage-S5 unsealed `dyn DynMiddleware` fat pointer (16 bytes, AppScope read-only table). */
typedef struct cm_dyn_DynMiddleware {
    const void*                    data;
    const cm_vtbl_DynMiddleware*   vtbl;
} cm_dyn_DynMiddleware;
_Static_assert(sizeof(cm_dyn_DynMiddleware) == 16, "dyn fat pointer must be 16 bytes");
```

### 7.2 Lowered C Call Graph for a Static 5-Phase Pipeline

After `mono.rs` specializes `mw_firewall_execute[CheckoutChain]` and lowers `ENDPOINTS.call(req.route_key, ...)`, `gcc -O2` sees a straight-line nested call tree with **zero closure environments, zero heap function pointers, and deterministic `rt_arena_free` cleanup**:

```c
cm_safe_wire_response cm_mw_firewall_execute__CheckoutChain(
    const cm_app_edge_deps* app, cm_wire_request* req)
{
    /* Phase 1a: Pre-scope bulkhead (< 1 us, 0 arena cost) */
    cm_opt_bulkhead_permit bh = cm_bulkhead_try_acquire(&app->edge_bulkhead);
    if (!bh.is_some) {
        return cm_mw_static_503_shed(app->firewall_epoch);
    }
    /* Phase 1b: W3C traceparent + Context + APM root span (0 allocs in ring) */
    cm_context ctx = cm_mw_extract_context(app, req);

    /* Phase 2a: Open ReqScope arena (64 KiB budget; CauseBuf stays 0 B unless Err) */
    int64_t ar_req = rt_arena_new(/*budgeted=*/1, /*budget=*/65536);
    cm_req_scope scope = cm_req_scope_init(ar_req, req->proto);

    /* Phases 2b -> 2c -> 2d -> 3 -> 4: direct monomorphized C calls (inlined by gcc -O2) */
    cm_res_AppError_WireResponse res =
        cm_mw_rate_limit_step__AuthnStep(app, &ctx, &scope, req);

    /* Phase 1 Firewall catch: fail-closed Problem / GrpcSafeStatus + redacted internal log */
    cm_wire_response out_resp;
    if (res.tag == 0) {
        out_resp = cm_mw_firewall_scrub_and_encode(app, &ctx, &scope, &res.u.err, req);
    } else {
        out_resp = res.u.ok;
    }

    /* Phase 5: Mandatory security headers (no-store if scope.touched_sensitive), APM end, LIFO close */
    cm_mw_apply_outbound_headers(&ctx, &scope, &out_resp);
    cm_apm_span_end(app->apm_rec, ctx.span_handle);
    cm_req_scope_lifo_close(&scope);   /* LIFO: PgTx (if open) -> Pooled[PgConn] -> Permits -> CancelToken */
    rt_arena_free(ar_req);             /* O(1) slab release; poisons 0xDD under RT_ARENA_GUARD */
    cm_bulkhead_release(&app->edge_bulkhead, bh.val);

    return (cm_safe_wire_response){ .inner = out_resp, .firewall_epoch = app->firewall_epoch };
}
```

---

## 8. Invariants Mapped to `ARCHITECTURE.md` (`G1`–`G8`) & `FAILURE_MODEL.md`

### 8.1 Core Guarantee Enforcement Matrix (`G1`–`G8`)

| Guarantee ([ARCHITECTURE.md](ARCHITECTURE.md) §4) | Mechanism in `std/err` & `std/middleware` | Enforcement Level & Diagnostic Codes |
|---|---|---|
| **G1 Memory safety** | `CauseBuf` and decoded wire scratch slices live in `arena req budget N`; `AppError` holds zero arena interior pointers; linear `PgTx` and permits close once in LIFO order. | **Compiler-enforced:** `E0102` (double-send of `SafeWireResponse`), `E0107` (unclosed linear resource), `E0118` (alias rule), `E0201`–`E0204` (arena escape); **runtime-checked:** `RT_ARENA_GUARD` + ASan. |
| **G2 Isolation (no data races)** | `ReqScope` and `WireRequest` are shard-local `unique type`s; cross-riverflow `std/obs` and `CAIMAUD1` `AuditSink` use typed `Channel`s; `dyn DynMiddleware` is `!Send`. | **Compiler-enforced:** `E0401`/`E0403` (`!Send` handles and `dyn` cannot cross riverflows), `E0407` (no mutable globals). |
| **G3 Effect honesty** | Static pipelines declare exact effect unions (`Net`, `Disk`, `Clock`, `Rand`, `Suspend`, `Foreign[*]`); pure `--seed` `PureMwStep` pipelines forbid `Net`, `Disk`, and `Foreign`. | **Compiler-enforced:** `E0301` (`R-EFF-1`, `R-EFF-2`); **tool-checked:** `caiman-proto --audit` effect call-site table. |
| **G4 Failure discipline** | Recoverable errors are `Result[AppError, T]` (`E` first); must-use checks prevent dropped errors; `0` hidden throws; panics reserved strictly for broken invariants. | **Compiler-enforced:** `E0501` (`impl Error`), `E0502`/`E0503` (`?` & `Convert`), `E0504` (unused `Result`). |
| **G5 Type & classification discipline** | `Classified[T]` refused in `CauseFrame`, `FieldViolation`, `Problem`, `obs_f_*`, and `apm_span_tag_*`; `impl Error` holding `Classified` must set `personal: true`; retries require `Idempotent`. | **Compiler-enforced:** `E0405`/`E0408` (`Idempotent`), `E0406` (`Loggable`), `E0501` (`personal: true`), `E1002` (`disk_write`), `E1401` (type mismatch), `E1407` (exhaustive `ProblemKind` match). |
| **G6 Boundaries** | `SafeWireResponse`, `AppError`, `Problem`, `Capability`, `AuthPrincipal`, and `AuditSink` are `opaque` in their package manifests; layer DAG strictly increasing (`std/err` L2 -> `std/middleware` L5). | **Compiler-enforced:** `E0706` (`opaque` forgery/field read), `E1501` (`__cls_unwrap`/`__cls_audit_send` confined to `std/classified.cm`), `E1504` (layer order), `E1505` (`shared` boundary). |
| **G7 Cancellation & termination** | `Context.deadline_mono_ms` + `net_deadline` bracket every I/O wait; compiler-inserted `Suspend` cancellation points unwind `PgTx` and permits within bounded `on_unwind` deadlines; no recursive suspension. | **Compiler-enforced:** `E0119` (owned temporaries across `Suspend`), `E0805` (`on_unwind` deadline required), `E1101` (no recursive `Suspend`). |
| **G8 Execution target** | Pure value/arena IR representation introduces zero host-specific IR assumptions. | **Compiler-enforced:** unchanged (`E0901` reserved). |

### 8.2 Coverage of `FAILURE_MODEL.md` Categories (`1`–`18`)

| Category ([FAILURE_MODEL.md](FAILURE_MODEL.md)) | Pipeline Phase & Representation | Default Policy in `std/err` & `std/middleware` |
|---|---|---|
| **1. Expected domain error** | Phase 3/4 `Result[AppError, T]` (`Validation`, `NotFound`, `Conflict`, `PreconditionFailed`) | Opted in via `.public(...)`; `Validated` maps to `field_errors` with `0` echoed input values; `CauseChain` stays internal. |
| **2. Transient external failure** | Phase 4 `Result[AppError, T]` (`retryable: true`, e.g. `PgError::Serialization` `40001`, `Unavailable`) | Retried only inside `Idempotent` combinators (`E0405`); if surfaced to wire, emits `503`/`409` (`ABORTED` `10` / `UNAVAILABLE` `14`) + `Retry-After`. |
| **3. Permanent external failure** | Phase 2/4 `Result[AppError, T]` (`retryable: false`) | Never retried; counts toward `std/resilience` `CircuitBreaker` failure ring; defaults to `500 Internal` unless explicitly `.public(...)`. |
| **4. Deadline exceeded** | Phase 1–4 `Context.deadline_mono_ms` / `IoError::TimedOut` / `GrpcStatus::DeadlineExceeded` | Cancels downstream work, runs `PgTx` `on_unwind` rollback + `CancelRequest`, returns `ProblemKind::Timeout` (`504` / gRPC `4`). |
| **5. Cancellation (client EOF / parent stop)** | Signal at `Suspend` checkpoint (never caught as `Result`, `E0801`) | Riverflow unwinds immediately: LIFO `on_unwind` rolls back `PgTx`, returns permits, frees `arena req`, and closes/retires transport stream. |
| **6. Resource / arena budget exhaustion** | Phase 1 `Bulkhead`, Phase 2 `gcra` `TableFull`, or `arena req budget N` | Bounded channels/tables reject explicitly (`503` / `429`); exceeding `arena req budget N` aborts the offending riverflow cleanly before heap exhaustion. |
| **8 & 9. Bug / broken invariant / cleanup panic** | Runtime riverflow panic containment (lane 284) | Ends the faulting riverflow only; shard supervisor accounts restart intensity; peer connections on the shard keep running. |
| **13. Partial multi-step failure** | Phase 4 linear `PgTx` + `std/cqrs_pg` Outbox / `std/workflow` LIFO Saga | Uncommitted `PgTx` rolls back automatically on `?` or unwind; cross-service workflows trigger LIFO compensation (`std/workflow`). |
| **14. Compliance / audit failure** | Phase 2 `AuthzError::AuditUnavailable` or Phase 4 `AuditFail::Refused` | **Fails closed:** refuses `Capability` minting (`503` / `UNAVAILABLE`) and refuses `Classified` plaintext reveal (`500`); never falls back to unaudited access. |
| **17. Overload** | Phase 1 `Bulkhead` + Phase 2 `GCRA` / `AdaptiveLimiter` | Rejects in `< 1 us` before allocating `ReqScope` or checking out `PgConn`; answers `503`/`429` + `Retry-After`. |
| **18. Build & tooling errors** | Compile-time `E0406`, `E0501`, `E0706`, `E1002`, `E1401`, `E1407` | Refuses compilation if `SafeWireResponse` is bypassed, `Classified[T]` touches a wire/log sink, or `ProblemKind` lacks a protocol arm. |

---

## 9. Deterministic `--seed` Simulation & Pre-Registered Benchmarks

### 9.1 Deterministic `--seed` + `--test-clock` Simulation Strategy

Because production and simulation differ only in effect handlers ([ARCHITECTURE.md](ARCHITECTURE.md) §9 rule `R6`), `std/middleware` splits pure lifecycle orchestration (`PureMwStep`, `with Clock, Suspend`) from socket syscalls (`mw_*_send`). A deterministic harness (`prototype/tests/middleware_sim.rs` + `std/middleware/sim_harness.cm`) drives **200 seeds** (`--seed 1..200 --test-clock`) across both `--engine interp` and `--engine c --sanitize` (`ASan + UBSan + LSan`):

1. **Multi-Protocol Frame Matrix:** Each seed generates an interleaved workload of `500` requests across `Http1`, `Http2`, `Sse`, and `Grpc`, mixing valid traffic with seeded faults: Phase 1 bulkhead exhaustion, Phase 2 GCRA burst spikes, 30-day `--test-clock` jumps testing `AuthzError::Expired` dual-clock protection, `CAIMAUD1` `AuditSink` backpressure/closure, Phase 3 `Validated` 40-field error bombs (containing canary secret strings `"CANARY_PAN_4111"` and `"CANARY_JWT_SECRET"`), Phase 4 `PgError::Serialization (40001)` and raw SQL canary `"CANARY_SQL_DETAIL"`, and cooperative riverflow cancellation at every `Suspend` point.
2. **Five Seeded Invariants Checked on Every Seed (`0` Failures Required):**
   - **`S-INV-1` (Zero Canary Leakage):** Substring scan across every byte of `SafeWireResponse` (HTTP body/headers, SSE chunks, gRPC trailers) and unrevealed `std/obs` / `std/apm` buffers confirms `0` occurrences of `"CANARY_*"`.
   - **`S-INV-2` (Bijective Protocol Parity):** Every domain error replayed identically over `Http1`, `Http2`, and `Grpc` produces exact bijective `(http_status, grpc_status)` pairs matching Section 4.1, identical `Problem.public_code`, and identical `retryable`.
   - **`S-INV-3` (`no-store` Latch Completeness):** `100%` of responses whose `ReqScope` touched `AuthPrincipal`, `Capability`, or `Classified[T]` carry `Cache-Control: no-store`—including `200`, `403`, `409`, `422`, `500`, and `504` outcomes.
   - **`S-INV-4` (Strict LIFO Teardown & Zero Leak):** Resource close trace equals the exact reverse of resource open trace on every `Ok`, `Err`, and cancelled request, and `runtime_stat(2)` (`live_delta`) equals `0` at end of run.
   - **`S-INV-5` (Dual-Engine Bit-Exactness):** `interp` and `--run-c --from-mir` emit byte-identical `SafeWireResponse` payloads, `std/obs` JSON lines, and `CAIMAUD1` SHA-256 chain digests for every seed.

### 9.2 Pre-Registered Benchmark Budgets & Reversal Triggers

Following [DECISIONS.md](../../DECISIONS.md) 62.3, 73.1, 87.2, 103.54, and 118.65, all budgets below are **pre-registered** (`(unverified)` prior to implementation; sealed in `bench/primitives/predictions.json` before benchmarking) and measured on release builds (`C via gcc -O2`) with full provenance (compiler commit, `.cm` SHA-256, flags, host; instruction counts primary on the shared Apple Silicon Mac, paired native Linux runs on `aarch64-linux-gnu` and `x86_64-linux-gnu`):

| Prediction ID | Benchmark Workload | Pre-Registered Target (`(unverified)`) | Reversal Trigger |
|---|---|---|---|
| **`P-ERR-1`** | `Ok` path returning `Result[AppError, Int]` through 8 stack frames (`CauseBuf` unawakened) | **`0.0`** heap/arena allocs; **`<= 30`** extra instructions total vs `Result[DomainErr, Int]`. | If `48 B` `AppError` return-slot copying adds `> 50` instructions over 8 frames, shrink `AppError` to `24 B` (`int32_t` interned `root_code_id` + `packed_meta` + `domain_tag`). |
| **`P-ERR-2`** | `Err` path pushing 8 `CauseFrame`s + `err_to_problem_firewall` + `problem_encode_json` in `arena req` | **`0.0`** global heap allocs outside `arena req` (`1` lazy `512 B` arena slab); **`<= 3,500`** instructions total. | If JSON escaping + causal scan exceeds `5,000` instructions, pre-encode static `Problem` prefix templates per `ProblemKind` at `AppScope` startup. |
| **`P-MW-1`** | Phase 1 pre-scope bulkhead rejection (`503 SafeWireResponse`, `AppScope` only) | **`0.0`** allocs (`0` `rt_arena_new` calls); **`<= 1,500`** instructions (`< 1 us` `(unverified)`). | If `Context` header scan runs before `bulkhead_try_acquire` and pushes cost above `1,500` instructions, pin `bulkhead_try_acquire` strictly as the first statement of Phase 1. |
| **`P-MW-2`** | Full 5-phase monomorphized pipeline overhead (Firewall + GCRA + cached pure AuthZ + headers + APM/obs + LIFO + `rt_arena_free`, excluding socket I/O and asymmetric crypto) | **`0.0`** steady-state live allocs after `rt_arena_free`; **`<= 6,500`** instructions (`< 2 us` `(unverified)`); **`<= 1.05x`** instructions vs hand-inlined monolithic handler. | If nested monomorphized `MwStep` calls exceed `1.05x` instructions or raise front-end compile time by `> 8%` on a 50-route service, lower static middleware lists via a flat sequential phase loop in `mono.rs`. |

---

## 10. Open Owner Decisions (`O1`–`O5`)

Count of open decisions: **`5`** (`O1`–`O5`).

| ID | Question | Options & Concrete Trade-Offs | Clear Recommendation | Reversal Trigger |
|---|---|---|---|---|
| **`O1`** | How should `.context(...)` and `.with_kv_*` attach `CauseFrame`s to the request arena without violating `E0202`/`E0203`? | **A. Explicit `scope.cause_buf` (`err_context(scope.cause_buf, err, ...)` / `res_context`):** `+0` hidden runtime state, `"a line means what it says"`, `AppError` stays pure `48 B` `Send`; requires passing `var CauseBuf` (or `var ReqScope`) where breadcrumbs are added.<br>**B. Implicit riverflow-local causal ring pointer in `rt_fhdr`:** omits `scope` argument on `.context("op")`, but introduces hidden ambient state across calls.<br>**C. Inline 4-frame array inside `AppError`:** zero `CauseBuf` parameter, but bloats every `Result[AppError, T]` to `176 B` on the `Ok` hot path. | **Recommend Option A** (`48 B` `AppError` + explicit `var CauseBuf` inside `ReqScope`). Domain leaf errors convert via `?` with `0` arguments (`Convert`), while application/handler boundaries already hold `scope: var ReqScope`. | If `> 20%` of pure domain helper functions that do not take `ReqScope` require multi-frame `.context(...)` wrapping in the first production service migration, switch to Option B's bounded riverflow-local ring pointer. |
| **`O2`** | Should `ProblemKind::Validation` emit HTTP `422` + `400` via `syntax_err` flag, or split into two `ProblemKind` variants? | **A. Keep 10-variant `ProblemKind::Validation` (`422` semantic/schema default, `400` when `syntax_err == true`, both gRPC `INVALID_ARGUMENT`):** preserves exact 10-to-10 `ProblemKind <-> GrpcStatus` bijection and [HTTP_REST_DESIGN.md](HTTP_REST_DESIGN.md) §7 `400` vs `422` HTTP semantics.<br>**B. Emit `400` for all `Validation` errors:** simpler HTTP table, loses RFC 9110 §15.5.21 distinction between unparseable JSON and field rule violations.<br>**C. Add 11th `ProblemKind::MalformedSyntax`:** two variants collapse onto gRPC `INVALID_ARGUMENT (3)`, losing strict reverse bijection from gRPC. | **Recommend Option A.** Keeps both RFC 9110 (`400` syntax vs `422` semantic) and strict `ProblemKind <-> GrpcStatus` bijection intact. | If OpenAPI generators or downstream gRPC gateways require distinct enum variants for `400` vs `422`, adopt Option C and carry `x-problem-kind` in gRPC metadata. |
| **`O3`** | How should `std/rest.cm`'s existing `{"error":{...}}` body coexist with RFC 9457 `application/problem+json`? | **A. `std/middleware` + `std/err` emit RFC 9457 `application/problem+json`, while `std/rest.cm` keeps `rest_error_plain` unchanged and exposes `problem_from_rest_decode`:** zero breakage to validated lane 334 tests; clean upgrade path.<br>**B. Rewrite `std/rest.cm` `rest_error_plain` to RFC 9457 immediately:** requires updating lane 334 spec and corpus expectations. | **Recommend Option A** for this wave, preserving validated `std/rest.cm` artifacts untouched. | Before v1.0 public API freeze, if zero external callers depend on `rest_error_plain`'s four-field shape, deprecate `rest_error_plain` in favor of `problem_encode_json`. |
| **`O4`** | Should `std/middleware` v1 ship static monomorphized pipelines first and stage unsealed `dyn DynMiddleware` as an opt-in compiler slice (`MW-06`), or block on Stage-S5 vtables? | **A. Ship static `MwStep` + `Registry` first (`MW-01..MW-05`, `+0` compiler changes beyond `ERR-01`), then land Stage-S5 unsealed `dyn DynMiddleware` in `MW-06`:** unblocks 100% of zero-alloc static services immediately while isolating compiler vtable work.<br>**B. Block all of `std/middleware` on Stage-S5 unsealed `dyn Trait`:** delays Phases 1–5 delivery.<br>**C. Support only `sealed trait` plugin enums permanently:** misses Core Identity Feature #3 (`AGENTS.md` `103.26`). | **Recommend Option A.** Delivers static zero-alloc pipelines immediately and lands Core Identity Feature #3 (`unsealed dyn Trait`) cleanly in `MW-06`. | If Stage-S5 `unsealed dyn` increases front-end check time by `> 10%` or complicates `mir_verify.rs` `E0119` liveness, ship v1.0 with closed-world `sealed trait` plugin dispatch and move open `dyn` vtables to v1.1. |
| **`O5`** | What is the availability vs compliance policy when `CAIMAUD1` `AuditSink` is unavailable during error handling? | **A. Fail closed (`503` / `Err(AuditFail::Refused)`) on `Capability` minting (Phase 2d) and `Classified` reveal (Phase 4/5), while non-revealed scrubbed `Problem` responses (`401`, `422`, `429`, `500`) still answer on wire and increment `caiman_mw_audit_degraded_total`:** satisfies [FAILURE_MODEL.md](FAILURE_MODEL.md) category 14 without blinding edge rate-limiting.<br>**B. Fail every HTTP/gRPC response with `503` whenever `AuditSink` blocks:** turns audit disk saturation into total edge blackout (including `429` shed responses).<br>**C. Drop audit entries on full channel:** violates [FAILURE_MODEL.md](FAILURE_MODEL.md) rule 5 (rejected). | **Recommend Option A**, with an opt-in per-route flag `require_sync_audit_on_auth_deny: Bool` (default `false`, configurable `true` for regulated admin routes). | Regulated deployments whose compliance charter mandates synchronous durable logging of every denied `401`/`403` attempt enable `require_sync_audit_on_auth_deny = true` per route group. |

---

## 11. Implementation Backlog Breakdown

Count of proposed work items: **`10`** (`ERR-01`–`ERR-04`, `MW-01`–`MW-06`), ready to be filed in `BACKLOG.md` (`<= 5` testable blocking criteria per item, sizes `S` or `M`).

### `ERR-01` — `impl Error` Field Defaults, Fail-Closed `Classified` Taint & `ErrorMeta` Intrinsics
- **Size:** `S` | **Depends on:** none
- **File scope:** `prototype/src/types.rs`, `prototype/src/mono.rs`, `prototype/src/audit.rs`, `prototype/src/rule_tests.rs`, `prototype/tests/err_meta_01.rs`
- **Blocking criteria (`4`):**
  1. `impl Error for E { code: "E_FOO" }` compiles on both `interp` and `c` with `retryable == false` and `personal == false`, while omitting `code` or passing an empty string fails with `E0501`.
  2. Any struct or enum transitively holding `Classified[Int]` or `Classified[Str]` whose `impl Error` omits `personal: true` or sets `personal: false` fails compilation with `E0501`.
  3. `error_code[E]()`, `error_retryable[E]()`, and `error_personal[E]()` lower in `mono.rs` to static constants with `0` runtime allocations (`runtime_stat(0)` delta `== 0`) and bit-identical results on `interp`, `--run-c`, and `--run-c --from-mir`.
  4. `python3 tools/complexity_ratchet.py` exits `0` with `+0` delta across all six counters, and `caiman-proto --audit` lists resolved `(code, retryable, personal)` fields.

### `ERR-02` — `std/err` Core: `48 B` `AppError`, Arena-Backed `32 B` `CauseFrame` & Typed Inspection
- **Size:** `M` | **Depends on:** `ERR-01`
- **File scope:** `std/err/caiman.toml`, `std/err/err.cm`, `prototype/tests/err_pkg.rs`
- **Blocking criteria (`5`):**
  1. `AppError` (`48 B` in C verified via `_Static_assert`) preserves `(code, retryable, personal)` across `?` (`impl Convert[DomainErr, AppError]`), and `personal` is monotonically sticky (`true` can never revert to `false`).
  2. Unawakened `CauseBuf` allocates `0` bytes on `Ok` paths; pushing `1..16` `.context` / `.with_kv_*` frames allocates exactly `1` `512 B` `Bytes` inside `arena req` (`0` global `malloc` post-reset, `live_delta == 0` under LSan).
  3. Pushing `> 16` frames saturates gracefully (`frame_dropped` incremented, `0` panics, `0` extra allocations).
  4. `err_is_code`, `err_chain_has_code`, `err_kind`, `err_is_retryable`, `err_is_personal`, and `err_domain_tag` pass normal and edge `examples` rows on both `interp` and `c`.
  5. Passing `Classified[Str]` or `Classified[Int]` to any `err_with_kv_*` or `err_public` function fails compilation with `E1401` (`compile_fail` test).

### `ERR-03` — Bijective `ProblemKind`, RFC 9457 `Problem`, `GrpcSafeStatus`, SSE & `Validated` Bridge
- **Size:** `M` | **Depends on:** `ERR-02`
- **File scope:** `std/err/problem.cm`, `std/err/grpc_status.cm`, `prototype/tests/err_problem_bijection.rs`
- **Blocking criteria (`5`):**
  1. Exhaustive forward and reverse mapping tests verify all `10` `ProblemKind` variants against canonical HTTP statuses and `std/grpc_ipc` `GrpcStatus` codes on both engines.
  2. `problem_encode_json` emits RFC 9457-compliant `application/problem+json` escaping control bytes and UTF-8 edge cases identically to a Python reference oracle across 200 seeded inputs.
  3. `err_from_violations` and `problem_from_rest_decode` map `Validated[FieldViolation, T]` (`<= 32` entries, excess counted in `truncated_fields`) and `std/rest.cm` decode errors without ever echoing offending values or unknown JSON keys.
  4. `problem_encode_grpc` and `problem_encode_sse_terminal` produce valid `std/grpc_ipc` trailers and `std/sse` `event:problem` frames with `0` `\r`/`\n`/`\0` injection vulnerabilities.
  5. `ERR-02` and `ERR-03` meet pre-registered budgets `P-ERR-1` and `P-ERR-2` on release `C via gcc -O2`.

### `ERR-04` — Fail-Closed PII Firewall & Audited Reveal Integration
- **Size:** `S` | **Depends on:** `ERR-03`
- **File scope:** `std/err/firewall.cm`, `prototype/tests/err_pii_firewall.rs`
- **Blocking criteria (`4`):**
  1. Any `AppError` lacking `.public(...)` maps unconditionally to `ProblemKind::Internal` (`500`, gRPC `13`, `"INTERNAL_ERROR"`, generic detail + `trace_id` only), withholding `root_code`, `domain_tag`, and `CauseFrame` strings.
  2. Any `AppError` with `personal == true` strips custom dynamic `detail` text on wire and scrubs tainted `CauseFrame` attributes to `"[REDACTED]"` in `std/obs` and `std/apm` sinks.
  3. `compile_fail` tests verify `E0406`, `E0706`, `E1002`, and `E1401` on every direct attempt to log, print, serialize, or forge `Problem` / `Classified[T]`.
  4. Revealed sensitive error diagnostics (`pg_error_text_into` pattern) release plaintext only when `__cls_audit_send` accepts `RevealEntry`, returning `Err(AuditFail::Refused)` on full `Fail`/`DropNewest`/`DropOldest` channels.

### `MW-01` — `std/middleware` Core Envelope, `SafeWireResponse` Witness & Phase 1 Edge Firewall
- **Size:** `M` | **Depends on:** `ERR-04`, sibling `D1` (`Context`)
- **File scope:** `std/middleware/caiman.toml`, `std/middleware/types.cm`, `std/middleware/firewall.cm`, `std/middleware/transports.cm`, `prototype/tests/mw_firewall_witness.rs`
- **Blocking criteria (`5`):**
  1. `SafeWireResponse` and `ReqScope` are `opaque` (`E0706` outside `std/middleware`) and `unique` (`E0102` on double-send); `mw_firewall_execute` is the sole constructor of `SafeWireResponse`.
  2. `compile_fail` tests prove that passing `WireResponse` or `Result[AppError, WireResponse]` to `mw_http1_send`, `mw_h2_send`, `mw_sse_begin`, or `mw_grpc_send` fails with `E1401`, and forging `SafeWireResponse` fails with `E0706`.
  3. Phase 1 `bulkhead_try_acquire` sheds excess load with static `503 SafeWireResponse` + `Retry-After` in `0` allocations (`0` `rt_arena_new` calls), meeting pre-registered budget `P-MW-1`.
  4. Phase 1 extracts/mints W3C `traceparent` (`std/apm`), enforces `Context` deadlines (`grpc-timeout` and HTTP route caps), and opens/ends root `apm_span` with `steady_allocs_delta == 0`.
  5. HTTP/1.1, HTTP/2, SSE, and gRPC loopback integration tests pass under ASan, UBSan, and LeakSanitizer (`detect_leaks=1`).

### `MW-02` — Phase 2 `ReqScope` Security Middlewares (GCRA Rate Limit, `std/auth`, `std/authz` + Tenant RLS)
- **Size:** `M` | **Depends on:** `MW-01`, sibling `D2` (`ReqScope`)
- **File scope:** `std/middleware/phase2_security.cm`, `prototype/tests/mw_phase2_security.rs`
- **Blocking criteria (`5`):**
  1. `mw_rate_limit_step` enforces `std/resilience` GCRA with `0` steady-state heap allocations and answers `429` (`RESOURCE_EXHAUSTED`) + ceiling `Retry-After` on burst overflow.
  2. `mw_authn_step` verifies PASETO v4 / JWT / RFC 8705 mTLS thumbprints (`std/auth`), populates `scope.principal`, latches `scope.touched_sensitive = true`, and short-circuits invalid/replayed tokens with `401` (`UNAUTHENTICATED`) without echoing token bytes.
  3. `mw_authz_step` mints `opaque Capability` and 32-byte `tenant_digest` via `authz_authorize_with_deadline`, answering `403` (`PERMISSION_DENIED`) on policy/tenant mismatch.
  4. Closing or saturating `CAIMAUD1` `AuditSink` causes `mw_authz_step` to fail closed (`503` / `UNAVAILABLE`) with zero `Capability` minted.
  5. 30-day `--test-clock` forward/backward skew probes confirm dual-clock expiration safety on both engines.

### `MW-03` — Phase 3 Route-Group Filters (`AntifraudMiddleware`, `IdempotencyMiddleware` & `Validated` Decode)
- **Size:** `M` | **Depends on:** `MW-02`, sibling `D2` (`Validated`)
- **File scope:** `std/middleware/phase3_filters.cm`, `prototype/tests/mw_phase3_filters.rs`
- **Blocking criteria (`4`):**
  1. `mw_antifraud_step` executes pure-Caiman `std/mlscore` / `std/rules` inside `arena req` with `0` global heap allocations, rejecting scores above threshold with `403` `"RISK_DECLINED"`.
  2. `mw_idempotency_step` rejects missing/malformed `Idempotency-Key` headers on mutating routes (`422`) and binds `(idem_key, body_sha256)` into `ReqScope`.
  3. `mw_decode_validate_step` enforces `Content-Type`, body caps (`413`), `proto3` depth caps (`<= 64`), `classified_fields` wrapping (`touched_sensitive = true`), and `Validated[FieldViolation, T]` -> `422` `field_errors` with `0` DB pool checkouts on rejection.
  4. All Phase 3 filters execute identically on `--engine interp` and `--engine c --sanitize`.

### `MW-04` — Phase 4 Lazy UoW / Outbox & Phase 5 Outbound Headers + Deterministic LIFO Teardown
- **Size:** `M` | **Depends on:** `MW-02`, `MW-03`
- **File scope:** `std/middleware/phase4_uow.cm`, `std/middleware/phase5_outbound.cm`, `prototype/tests/mw_uow_lifo.rs`
- **Blocking criteria (`5`):**
  1. `Lazy[Pooled[PgConn]]` performs `0` pool checkouts when Phases 1–3 short-circuit or a handler returns from cache.
  2. Phase 4 commits `PgTx` + transactional outbox atomically on `Ok` (returning stored response bytes on `pg_fenced_tx` idempotent replay, or `409 Conflict` if `body_sha256` differs) and executes deterministic `ROLLBACK` via `on_unwind` on `Err` or mid-query riverflow cancellation.
  3. Phase 5 auto-injects `Cache-Control: no-store`, `Pragma: no-cache`, and `Vary: Authorization` whenever `scope.touched_sensitive == true` (overwriting permissive downstream headers on both `2xx` and `4xx/5xx`), plus HSTS, `X-Content-Type-Options: nosniff`, and `Retry-After`.
  4. Awakened resources close in strict LIFO order across `Ok`, `Err`, and cancellation paths, followed by `rt_arena_free` (`live_delta == 0` across 10,000 requests under LSan + `RT_ARENA_GUARD`).
  5. Full 5-phase monomorphized pipeline meets pre-registered budget `P-MW-2` on release `C via gcc -O2`.

### `MW-05` — 200-Seed Multi-Protocol Chaos & Canary Firewall Verification Suite
- **Size:** `S` | **Depends on:** `MW-04`
- **File scope:** `std/middleware/sim_harness.cm`, `prototype/tests/middleware_sim.rs`, `docs/spec/STD_{ERR,MIDDLEWARE}.md`
- **Blocking criteria (`4`):**
  1. 200-seed deterministic simulation (`--seed 1..200 --test-clock`) over `Http1`, `Http2`, `Sse`, and `Grpc` frames passes `S-INV-1` through `S-INV-5` with `0` canary substring leaks and `0` leaked allocations.
  2. `interp` and `--run-c --from-mir` produce byte-identical responses, `std/obs` lines, and `CAIMAUD1` audit digests across all 200 seeds.
  3. Normative specifications, `// core:` annotations, `DOCS_MAP.md` rows, and `tools/macos/expectations.tsv` entries pass `docs_lint.py`, `links_check.py`, and `core_map.py --check`.
  4. Both Mac merge gates (`MACOS: PASS` and Linux arm64 VM `PRE-PUSH: PASS` via `host_lease.py`) pass clean.

### `MW-06` — Stage-S5 Optional `unsealed dyn DynMiddleware` Plugin Vtables & Closed-World Devirtualization
- **Size:** `M` | **Depends on:** `MW-04`, owner confirmation of `O4`
- **File scope:** `prototype/src/types.rs`, `prototype/src/mono.rs`, `prototype/src/cgen_mir.rs`, `prototype/src/cgen.rs`, `std/middleware/plugins.cm`, `prototype/tests/mw_dyn_plugins.rs`
- **Blocking criteria (`5`):**
  1. Object-safe (`R-TRT-6`) unsealed `dyn DynMiddleware` lowers to a 16-byte `{ data, vtbl }` fat pointer in C (`!Send` `E0403`, rejecting arena/resource receivers with `E0601`) at `+0` keywords and `+0` new error codes.
  2. Closed-world single-package `DynMiddleware` sets devirtualize in `mono.rs` to tag switches / direct calls (`Core Identity Feature #3`).
  3. `PluginChain` executes `before` in `0..k` order (supporting short-circuit) and `after` in `k-1..=0` LIFO order with `0` per-request heap allocations.
  4. `mir_verify.rs` `E0119` suspension backstop and `interp` vs `c` differential tests pass across 50 adversarial plugin shapes.
  5. Front-end check time on the [FRONT_PHASE_PROFILE.md](../measurements/FRONT_PHASE_PROFILE.md) corpus stays within `<= 1.05x` baseline (`< 1.10x` reversal bar of `O4`).
