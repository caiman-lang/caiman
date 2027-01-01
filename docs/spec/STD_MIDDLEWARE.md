# std/middleware: 5-phase monomorphized lifecycle pipeline and SafeWireResponse PII firewall witness

Status: current
Area: stdlib
Covers: std/middleware/caiman.toml, std/middleware/types.cm, std/middleware/firewall.cm, std/middleware/transports.cm, std/middleware/phase2_security.cm, std/middleware/phase3_filters.cm, std/middleware/phase4_uow.cm, std/middleware/phase5_outbound.cm, std/middleware/sim_harness.cm, prototype/tests/mw_firewall_witness.rs, prototype/tests/mw_phase2_security.rs, prototype/tests/mw_phase3_filters.rs, prototype/tests/mw_uow_lifo.rs, prototype/tests/middleware_sim.rs

**Child sentence:** A request passes through five nested gates on the way in and unwinds them in reverse on the way out, and no socket writer can send a response that did not pass through the error and PII firewall.

`std/middleware/` (`layer = 5`, `opaque = ["SafeWireResponse", "ReqScope"]`, `B-2510`..`B-2514`) composes `std/ctx`, `std/err`, `std/apm`, `std/resilience`, `std/auth`, `std/authz`, `std/mlscore`, `std/rules`, `std/grpc_ipc`, `std/h2_server`, `std/sse`, `std/httpnet`, and `std/postgres` into a unified Russian-doll middleware pipeline across HTTP/1.1, HTTP/2, SSE, and gRPC with zero per-request closure allocations.

Design reference: `docs/design/ENTERPRISE_ERRORS_AND_MIDDLEWARE_PIPELINE_SPEC.md` sections 5, 6, 7.2, 8, 9, and 11 (`MW-01`..`MW-05`).

## 1. Compile-time `SafeWireResponse` witness and transport boundary (`B-2510`)

`std/middleware/caiman.toml` declares `opaque = ["SafeWireResponse", "ReqScope"]`. Both types are `unique type`s; only `mw_firewall_execute` (production, `firewall.cm`), `mw_firewall_execute_pure` (pure dual-engine simulation, `phase5_outbound.cm`), `mw_firewall_execute_sync` (zero-suspend monomorphized worker, `firewall.cm`), and the static-only overload shedder `mw_firewall_shed_503` (`firewall.cm`) construct `SafeWireResponse`, and all four transport exit writers consume `own resp: SafeWireResponse` by value:

| Attempt outside `std/middleware` | Compiler Error | Rule |
|---|---|---|
| Construct `SafeWireResponse { ... }` or `ReqScope { ... }`, or read/write fields directly | `E0706` | `R-VIS-6` |
| Pass `SafeWireResponse` twice to `mw_http1_send`, `mw_h2_send`, `mw_sse_begin`, or `mw_grpc_send` | `E0102` | `R-OWN-2` |
| Pass unscrubbed `WireResponse` or `Result[AppError, WireResponse]` to any transport writer | `E1401` | `R-TYP-1` |
| Return a `Cancelled` error variant instead of cooperative cancellation signal | `E0801` | `R-CAN-1` |

Transport exit writers (all `<= 6` parameters):
- `mw_http1_send(c, st, lim, own resp)`: writes HTTP/1.1 status, `Date`, headers, `Content-Length`, `Connection`, and body directly via `std/http` `http_w_*` helpers and `tcp_write`.
- `mw_h2_send(stream_id, h2_conn, c, own resp, write_ms)`: encodes HPACK headers + HTTP/2 `HEADERS`/`DATA` frames via `std/h2_server`.
- `mw_sse_begin(c, hub, own resp, write_ms)`: starts SSE stream via `std/sse`, or emits a scrubbed terminal `event: problem` chunk on `4xx`/`5xx`.
- `mw_grpc_send(stream_id, h2_conn, c, apm_rec, own resp, write_ms)`: encodes unary gRPC response or `Trailers-Only` status via `std/grpc_ipc`.

## 2. Five-phase request lifecycle

### Phase 1 — Pre-arena edge bulkhead, W3C trace, deadline, and firewall (`firewall.cm`)
1. **Statement 1 (`P-MW-1` invariant):** `bulkhead_try_acquire(app.edge_bulkhead)` runs before `rt_arena_new` and before APM/Context parsing. When saturated, Phase 1 increments the shed counter and returns a pre-baked static `503` / gRPC `14 UNAVAILABLE` `SafeWireResponse` (`Retry-After: 1`) with `0` allocations and `0` `rt_arena_new` calls.
2. **W3C `traceparent` & root span:** parses `traceparent` via `apm_parse_traceparent` (rejecting version `ff` and all-zero IDs; falling back to `obs_rid_next`), opens a root `std/apm` span, and attaches the trace to `Context`.
3. **Deadline enforcement:** parses `grpc-timeout` (`grpc_parse_timeout_ns`) or `Request-Timeout` and clamps against `route_max_timeout_ms`. Already-expired budgets short-circuit immediately with `504` / gRPC `4` (`DEADLINE_EXCEEDED`).
4. **Error & PII firewall:** wraps Phases 2–5 inside `arena req_ar budget 65536`; any `Err(AppError)` is scrubbed via `err_to_problem_firewall`, logged once via `err_format_obs_line` with `[REDACTED]` taint enforcement, and encoded into protocol-appropriate wire payloads (`application/problem+json`, `GrpcSafeStatus`, or SSE `event: problem`).

### Phase 2 — `ReqScope` security gates (`phase2_security.cm`)
- **`mw_rate_limit_check`:** enforces `std/resilience` SwissTable v2 GCRA (`gcra_check_slice_at`) with `0` steady-state live allocations, answering `429` / gRPC `8` (`RESOURCE_EXHAUSTED`) + ceiling `Retry-After` on overflow.
- **`mw_authn_verify_key` / `mw_authn_paseto_local`:** verifies PASETO `v4.public`/`v4.local` (via `AuthnKeyEnv` / `PasetoLocalEnv`) or hardened EdDSA/ES256/RS256 JWT + `ReplayRing` + RFC 8705 `cnf.x5t#S256` mTLS thumbprint binding (`ct_equal` against `req.peer_cert_sha256`). Rejects missing, invalid, expired, replayed, or unbound credentials with `401` (`UNAUTHENTICATED`) and `0` echoed token bytes; atomically latches `scope.touched_sensitive = true`.
- **`mw_authz_bind_proof` / `mw_authz_authorize` / `mw_authz_pure_check`:** enforces `std/authz` dual-clock expiration (resistant to 30-day forward/backward clock skew), RBAC + fail-closed ABAC + constant-time tenant isolation (`403` `PERMISSION_DENIED`), and fail-closed `CAIMAUD1` `AuditSink` persistence (`503` `UNAVAILABLE` with `0` Capabilities minted when audit is closed, saturated, or past deadline).

### Phase 3 — Route-group filters (`phase3_filters.cm`)
- **`mw_antifraud_score_model` / `mw_antifraud_score_rules`:** executes pure-Caiman `std/mlscore` and `std/rules` scoring inside a bounded `16 KiB` arena (`0` global heap allocations, `0` outbound network I/O), rejecting scores above threshold with `403` `RISK_DECLINED`.
- **`mw_idempotency_check` / `mw_idempotency_check_pure`:** validates `Idempotency-Key` (`1..128` ASCII `[A-Za-z0-9._-]`, `422` on missing/malformed) on mutating routes and binds `(idem_key, body_sha256)` (`std/crypto` or pure FIPS 180-4 SHA-256) into `ReqScope`.
- **`mw_decode_validate_check` / `mw_classify_field` / `mw_validate_finish`:** enforces `Content-Type` (`415`), `max_body_bytes` (`413` / gRPC `8`), `proto3` and JSON nesting depth `<= 64` (`400`), `Classified[Str]` wrapping (`touched_sensitive = true`), and `ViolationBatch` -> `422` `field_errors` (`<= 32` entries + `truncated_fields`, `0` echoed raw values, `0` DB checkouts).

### Phase 4 — Lazy pooled UoW, outbox & linear rollback (`phase4_uow.cm`)
- **Lazy checkout:** `MwLazyPool` and `mw_uow_pg_fenced_exec` (`Channel[PgConn]` + `pg_fenced_tx`) perform `0` checkouts when Phases 1–3 short-circuit or a handler returns from cache.
- **Fenced idempotency & atomic commit/rollback:** replays stored response bytes when `(idem_key, body_sha256)` matches, answers `409 Conflict` when payload bytes differ, commits UoW + outbox atomically on `Ok`, and rolls back deterministically via `resource type MwTxGuard` (`on_unwind(self) deadline 5000`) on `Err` or cooperative riverflow cancellation at any `Suspend` checkpoint.

### Phase 5 — Outbound security headers & LIFO teardown (`phase5_outbound.cm`)
- Phase 5 filters every outbound response header with exact case-insensitive name matching (preserving unrelated headers such as `Color-Channel`, `Plasma`, and `Very`), always stripping any handler-supplied `Strict-Transport-Security`, `X-Content-Type-Options`, `X-Frame-Options`, `x-trace-id` (when tracing), and `Retry-After` (when set) before appending canonical values so downstream handlers cannot downgrade or duplicate security headers.
- Whenever `scope.touched_sensitive == true`, Phase 5 unconditionally strips `Cache-Control`, `Pragma`, and `Vary` and injects `Cache-Control: no-store`, `Pragma: no-cache`, and `Vary: Authorization` across `2xx`, `4xx`, and `5xx`. Both `mw_resp_ok` and `mw_resp_ok_scoped` validate `content_type` via CR/LF/NUL-rejecting `http_w_header` (falling back to `application/octet-stream`), and the sync fast path verifies exact byte-for-byte pre-sealed static headers rather than trusting mutable flags.
- Closes resources in strict LIFO order (`PgTx -> PoolLease -> BulkheadPermit -> DeadlineScope`) prior to `O(1)` arena teardown and bulkhead release.

## 3. Simulation invariants (`S-INV-1`..`S-INV-5`) & pre-registered ratchets

`std/middleware/sim_harness.cm` (`PureMwStep`, `with Clock, Suspend`, `0` `Foreign` effects, `0` `runtime_stat` calls) and `prototype/tests/middleware_sim.rs` run `200` deterministic seeds (`1..=200`) x `500` interleaved `Http1`, `Http2`, `Sse`, and `Grpc` requests (`100,000` requests total) under `--test-clock`:

- **`S-INV-1` (Zero Canary Leakage):** `0` `"CANARY_*"` substrings across all `SafeWireResponse` headers, bodies, gRPC messages, and unrevealed `std/obs` lines.
- **`S-INV-2` (Bijective Protocol Parity):** Exact bijective `(http_status, grpc_status)` mapping across all 10 `ProblemKind` variants.
- **`S-INV-3` (`no-store` Completeness):** `100%` of scopes touching `AuthPrincipal`, `Capability`, or `Classified[T]` emit `Cache-Control: no-store` across `2xx`, `4xx`, and `5xx`.
- **`S-INV-4` (Strict LIFO & Zero Leak):** Close trace equals exact reverse of open trace on `Ok`, `Err`, and cancel, with `runtime_stat(2)` `live_delta == 0` verified under ASan + UBSan + LSan (`detect_leaks=1`) and `-DRT_ARENA_GUARD`.
- **`S-INV-5` (Dual-Engine Bit-Exactness):** `--engine interp` and `--run-c --from-mir` emit byte-identical `wire_hash`, `obs_hash`, and `CAIMAUD1` SHA-256 `audit_chain_hash` digests across all 200 seeds.

Pre-registered performance ratchets (release `C via gcc -O2`):
- **`P-MW-1`:** Phase 1 pre-arena bulkhead shed: `0.0` allocations, `0` `rt_arena_new` calls, `<= 1,500 instructions:u`.
- **`P-MW-2`:** Full 5-phase monomorphized pipeline overhead: `0.0` steady-state live allocations, `<= 6,500 instructions:u`, `<= 1.05x` vs hand-inlined monolith.

Loopback transport integration tests bind exclusively to `127.0.0.1` on ephemeral ports returned by `common::free_ports`.
