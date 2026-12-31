# std/postgres: Pure-Caiman PostgreSQL v3 Wire Driver and Fenced Transactions

Status: current
Area: spec
Covers: std/postgres/caiman.toml, std/postgres/wire_v3.cm, std/postgres/scram.cm, std/postgres/postgres.cm, std/postgres/fenced.cm, std/postgres/migrations.sql

`std/postgres/` is a layer-3 package (`postgres`) implementing a pure-Caiman PostgreSQL v3 wire-protocol client over `std/net` (`tcp_connect_to`, `tcp_read`, `tcp_write`, `net_deadline`), `std/crypto`, and `std/tls` memory BIOs (`DECISIONS 117.335`), with zero `libpq` C dependency and zero language/runtime surface additions. Design: `docs/design/SQL_CLIENT_DESIGN.md` (sections 6-8) and `docs/design/DISTRIBUTED_ACTOR_MESH_AND_REACTOR_SCALE_SPEC.md`.

## 1. Package Manifest and Boundaries

- **Package:** `postgres` (`layer = 3`, `depends = ["std", "crypto", "tls"]`, `shared = ["std", "tls"]`, `exposes = ["*"]`).
- **Opaque types (`E0706` outside `postgres`):** `PgConn`, `PgTx`, `PgRows`.
- **Dual-engine split:**
  - `wire_v3.cm` has no `std.crypto` or `std.tls` imports and runs on both engines (`--engine both`: interpreter and C).
  - `scram.cm` pure SCRAM parsers/formatters (`scram_client_first`, `scram_parse_server_first`, `scram_parse_server_final`, `scram_b64_*`) run on both engines; PBKDF2/HMAC/CSPRNG paths (`scram_hi`, `scram_client_final`, `scram_verify_server_final`, `scram_random_nonce`) use `std/crypto` and run on `--engine c`.
  - `postgres.cm` and `fenced.cm` use `std/net` and `std/tls` and run on `--engine c`.

## 2. PII-Safe Error Model (`PgError`)

```caiman
enum PgError {
    Connect, Auth, Timeout, Protocol,
    Constraint(Int), Serialization, Fenced,
    TooManyRows, Limit, Closed, Other(Int)
}
```

- `PgError` carries numeric SQLSTATE codes only (`23xxx -> Constraint(sqlstate_int)`, `40001 -> Serialization`, `28xxx -> Auth`, `57014 -> Timeout`, others -> `Other(sqlstate_int)`), never raw server `ErrorResponse` `M` text that could echo bound PII parameters.
- Raw `ErrorResponse` message text is retained in `PgConn` internal scratch state and revealed solely through `pg_error_text_into(c, audit, principal, object, reason, out)`, which wraps the text via `classify(...)` and releases it only through `cls_reveal_str` (`std/classified.cm`) after emitting a `RevealEntry` on `audit`.
- Passwords are accepted as `Classified[Str]` (preventing `print`/`log` via `E0406`), unwrapped into fixed-capacity `secret_new` buffers, and scrubbed with `wipe` immediately after authentication.

## 3. Wire Codec and Parameterized SQL Guard (`wire_v3.cm`)

- **Frontend messages:** `StartupMessage` (`196608`), `SSLRequest` (`80877103`), `CancelRequest` (`80877102`), `PasswordMessage` / `SASLInitialResponse` / `SASLResponse` (`'p'`), `Query` (`'Q'`), `Parse` (`'P'`), `Bind` (`'B'`), `Describe` (`'D'`), `Execute` (`'E'`), `Sync` (`'S'`), `Terminate` (`'X'`).
- **Backend messages:** `Authentication` (`'R'`: `0`, `3`, `10`, `11`, `12`), `ParameterStatus` (`'S'`), `BackendKeyData` (`'K'`), `ReadyForQuery` (`'Z'`), `ErrorResponse` (`'E'`), `NoticeResponse` (`'N'`), `ParseComplete` (`'1'`), `BindComplete` (`'2'`), `RowDescription` (`'T'`), `DataRow` (`'D'`), `CommandComplete` (`'C'`), `NoData` (`'n'`), `EmptyQueryResponse` (`'I'`).
- **Hard bounds:** `PG_MAX_FRAME_BYTES = 16777216` (`Err(PgError::Limit)`), `PG_MAX_COLS = 1024` (`Err(PgError::Limit)`), `PG_DEFAULT_MAX_ROWS = 1000` (`Err(PgError::TooManyRows)` when query rows exceed `max_rows`).
- **Zero-copy `arena` decoding:** `pg_row_cell_span` and `pg_row_col_slice` compute column byte slices directly over the buffered frame (`borrow[buf] Slice`).
- **Parameter builder & SQL guard:**
  - `PgParams` (`pg_params_new`, `pg_params_push_int`, `pg_params_push_text`, `pg_params_push_null`, `pg_params_push_bytes`) sends values out-of-band in `Bind` (`'B'`) using text format (`0`) for ints/text and binary format (`1`) for `BYTEA`.
  - `sql_prepare_checked(sql, param_count)` rejects NUL bytes, single quotes (`'`), SQL comments (`--`, `/*`), mid-statement semicolons (`;`), and verifies that placeholders `$1..$N` match `param_count` (`0` SQL concatenation). `sql_ident(name)` validates `[A-Za-z_][A-Za-z0-9_]*` (`1..63` bytes).

## 4. Connections, TLS Upgrade, Cooperative Cancellation, and `PgTx` (`postgres.cm`)

- **Plaintext:** `pg_connect(host, port, user, db, password, deadline_ms)` opens TCP, runs `StartupMessage` + `SCRAM-SHA-256` (or cleartext), and returns `PgConn`.
- **TLS upgrade (`DECISIONS 117.335`):** `pg_open_tcp` -> `pg_ssl_request` (`SSLRequest` `80877103`, reads `'S'`/`'N'`) -> caller creates `TlsSession` via `tls_session_new` -> `pg_tls_connect` -> `pg_startup_tls`. Subsequent operations use `pg_exec_params_tls`, `pg_query_params_tls`, `pg_begin_tls`, `pg_commit_tls`, `pg_rollback_tls`, `pg_close_tls`. OpenSSL never touches a socket descriptor directly; `std/postgres` pumps `std/tls` over `Conn`.
- **Deadlines & cancellation:** Every socket wait is bracketed by `net_deadline(remaining_ms)` / `net_deadline(0)` and yields cooperatively so sibling riverflows continue executing during slow queries. Timeouts issue a best-effort side-channel `CancelRequest` when `backend_pid != 0` and mark the connection closed.
- **Linear transactions:** `pg_begin(own c, deadline_ms)` moves `PgConn` into `PgTx`. Queries execute through `pg_tx_exec_params` / `pg_tx_query_params`; `pg_commit` / `pg_rollback` consume `PgTx` and return `PgConn`. Unwinding a cancelled riverflow holding `PgTx` invokes `on_unwind` (`deadline 5000`), issuing best-effort `ROLLBACK` on plaintext connections and closing `PgConn` and its underlying `Conn`.

## 5. Fenced Idempotent Transactions (`fenced.cm`, `migrations.sql`)

`migrations.sql` defines `caiman_fence(fence_key, epoch)` and `caiman_idem(idem_key, result, created_at)`.

`pg_fenced_tx(c, fence_key, epoch, idem_key, sql, params, deadline_ms)` (and `pg_fenced_tx_tls`) executes atomically:

1. `BEGIN`
2. `UPDATE caiman_fence SET epoch = $2 WHERE fence_key = $1 AND epoch <= $2` (`0` rows affected -> `ROLLBACK` + `Err(PgError::Fenced)`).
3. `SELECT result FROM caiman_idem WHERE idem_key = $1` (if found -> `COMMIT` + return stored `Bytes` without re-executing `sql`).
4. Execute caller parameterized `sql` with `params` and extract result `Bytes`.
5. `INSERT INTO caiman_idem (idem_key, result) VALUES ($1, $2) ON CONFLICT (idem_key) DO NOTHING`.
6. `COMMIT` and return result `Bytes`.
