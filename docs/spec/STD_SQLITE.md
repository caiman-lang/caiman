# std/sqlite: SQLite through the F2 handle API, one connection handle that owns its statement table (lane 336)

Status: current
Area: spec
Covers: std/sqlite/caiman.toml, std/sqlite/sqlite.cm, std/sqlite/cm_sqlite.c, prototype/tests/sqlite_ffi.rs, prototype/tests/sqlite_ffi/app/main.cm, prototype/tests/sqlite_ffi/pragma/main.cm

`std/sqlite/` is a package of its own, `sqlite`, not a file of package `std`: a program that imports `std` alone does not link libsqlite3, and `std/caiman.toml` has no foreign section. An application imports it with `import std.sqlite.sqlite;`, names the package in its manifest (`depends = ["sqlite"]`) and declares `Foreign[Sqlite]` on every function that calls it. It is a **client** of the system library `libsqlite3` (3.31.0 or later; 3.53.4 on the test host): it builds no SQL parser, no executor and no engine. Decision record: DECISIONS 117.336. Design: docs/design/SQL_CLIENT_DESIGN.md. This lane is the first part of B-968; typed rows and the parameter guard (lane 337) and PostgreSQL (lane 338) are not here.

There is no interpreter stand-in: a stand-in would be an engine, and a fake that answers canned rows would let a program pass in the interpreter and mean nothing in C. The handle API runs on the C engine only (`caiman-proto --run-c`); the interpreter stops at the first handle call with `foreign function .. has no stand-in body; run it with --run-c`.

## 1. The functions

Every function below carries `Foreign[Sqlite]`. `i` counts parameters from 1 and columns from 0. A statement is an `Int` id (section 3).

| Function | Result | What it does |
| --- | --- | --- |
| `sqlite_open(path: borrow Str, read_only: Bool)` | `Result[SqlError, Db]` | opens `path` (`:memory:` allowed; an empty path is a private temporary database, as in SQLite) and hardens the connection (section 5); a path is a path, with no URI handling |
| `sqlite_exec(db, sql)` | `Result[SqlError, Int]` | one statement without parameters, rows discarded, the number of rows it changed |
| `sqlite_prepare(db, sql)` | `Result[SqlError, Int]` | exactly one statement; the statement id |
| `sqlite_finalize(db, st)` | `Result[SqlError, Unit]` | releases the statement |
| `sqlite_bind_int/_float/_null/_text/_blob(db, st, i, ..)` | `Result[SqlError, Unit]` | binds a value; text and blob are copied |
| `sqlite_step(db, st)` | `Result[SqlError, Bool]` | `Ok(true)` a row is ready, `Ok(false)` done |
| `sqlite_reset(db, st)` | `Result[SqlError, Unit]` | resets and clears every binding |
| `sqlite_columns(db, st)` | `Int` | the column count |
| `sqlite_col_name(db, st, i)` | `Result[SqlError, Str]` | the name; `Err(Utf8)` for bytes that are not UTF-8 |
| `sqlite_param_count(db, st)`, `sqlite_unbound(db, st)` | `Int` | the parameter count; the first 1-based index not bound since the last reset, 0 when all are bound |
| `sqlite_col_type(db, st, i)` | `Int` | 1 integer, 2 float, 3 text, 4 blob, 5 null; negative when there is no row, no such column or a stale id |
| `sqlite_col_int`, `sqlite_col_float` | `Int`, `Float` | the cell as SQLite converts it (text `abc` reads as 0); 0 without a row |
| `sqlite_col_text(db, st, i)` | `Result[SqlError, Str]` | the cell's bytes as a `Str`; `Err(Utf8)` when they are not valid UTF-8 |
| `sqlite_col_blob(db, st, i)` | `Result[SqlError, Bytes]` | the cell's bytes exactly as stored |
| `sqlite_changes(db)`, `sqlite_last_rowid(db)` | `Int` | rows changed by the last insert, update or delete (64-bit via `sqlite3_changes64` on SQLite >= 3.37.0); the rowid of the last insert |
| `sqlite_errcode(db)`, `sqlite_errmsg(db)` | `Int`, `Str` | the extended result code and the library's message of the last failure |
| `sqlite_live()`, `sqlite_closed()` | `Int` | connections open now and closed so far in this process |
| `sql_retryable(e: SqlError)` | `Bool` | true for `Busy` and `Locked` |

`enum SqlError { Busy, Locked, Constraint, Syntax, Misuse, Range, Io, Full, Corrupt, Limit, Utf8, ReadOnly, Other }` has an `Error` impl (code `"sql"`, not personal). The impl's `retryable` is one literal for the whole type and is `false`, so the per-value answer is `sql_retryable`. A program that matches on `SqlError` from another package ends the match with `_` (E0506).

Text and blob cells are copied into a caller `Bytes`; the library never returns a `Str`. F2 stops the program on a `Str` result that is not valid UTF-8 and SQLite stores any bytes in a TEXT column, so a corrupt cell is `Err(Utf8)` here and `sqlite_col_blob` still returns the bytes. A cell of another class is converted by SQLite: a NULL cell reads as the empty text, and an integer or float cell read as bytes or text is its decimal text (`sqlite_col_type` first tells which). A float cell is read straight from the cursor: a `Float` cannot be stored in a `Bytes` (B-1013).

**`Str` allocations and `--leaks`:** `sqlite_col_text`, `sqlite_col_name`, and `sqlite_errmsg` construct their `Str` result with `str_from_bytes` (`B-928`), whereas `sqlite_col_blob` returns `Bytes` directly and builds no `Str`. Under the pre-lane-350 C backend (`B-928`), `str_from_bytes` was not freed, so each call to `sqlite_col_text`, `sqlite_col_name`, or `sqlite_errmsg` left one live Caiman `Str` allocation at exit, meaning a `caiman test --leaks` unit calling those functions needed a `leaks_baseline.tsv` row (DECISIONS 117.47) or `// expect: leaks`, whereas `sqlite_col_blob` leaves nothing live. Since lane 350 (counted `Str` stage 1, DECISIONS 117.350), ordinary bindings, `Result` matches, and `discard` free that `Str` at exit (`live=0` under `caiman test --engine c --leaks`, `allocs=2, frees=2` per call vs `1/1` for `sqlite_col_blob`), while storing the returned `Str` in a stage-2 pinned holder (such as `Vec[Str]`, `Map`, `Cell`, or a channel) still pins it and leaves one live Caiman `Str` allocation at exit that requires `// expect: leaks` or a leaks baseline row (DECISIONS 117.47).

## 2. Status table

The shim answers a non-negative SQLite primary result code, or a negative status: minus an SQLite primary code (-1 to -255), or a code of the shim (-1000 and below). The wrappers map them to `SqlError`. The extended code is `sqlite_errcode`.

| Source | `SqlError` |
| --- | --- |
| SQLite 5 (BUSY) | `Busy` |
| SQLite 6 (LOCKED) | `Locked` |
| SQLite 19 (CONSTRAINT); extended 1555 duplicate primary key, 1299 NOT NULL, 275 CHECK | `Constraint` |
| SQLite 1 (ERROR) at prepare (syntax, a missing table or column) | `Syntax` |
| SQLite 1 (ERROR) at any other call (for example `integer overflow` in a step) | `Other` |
| SQLite 21 (MISUSE) | `Misuse` |
| SQLite 25 (RANGE): a bind index of 0 or above the parameter count | `Range` |
| SQLite 10 (IOERR), 14 (CANTOPEN) | `Io` |
| SQLite 13 (FULL) | `Full` |
| SQLite 11 (CORRUPT), 26 (NOTADB) | `Corrupt` |
| SQLite 18 (TOOBIG): SQL above 1,048,576 bytes | `Limit` |
| SQLite 8 (READONLY): a write through a read-only open | `ReadOnly` |
| any other SQLite code (for example the `not authorized` that `load_extension()` answers at a step, SQLite code 1) | `Other` |
| shim -1000: 64 live statements | `Limit` |
| shim -1001: a size above `INT_MAX` | `Limit` |
| shim -1002: a stale, negative or out-of-range statement id | `Misuse` |
| shim -1003: more than one statement in the text, none, or a text the authorizer refused (section 5) | `Misuse` |
| shim -1004: a text, blob or cell above 16,777,216 bytes | `Limit` |
| shim -1005: a column read with no current row | `Misuse` |
| shim -1006: a column index outside the statement | `Range` |
| bytes that are not UTF-8 in a name or a text cell | `Utf8` |

These rows are pinned by `prototype/tests/sqlite_ffi/errors/main.expected` and the lifetime and values programs.

## 3. The handle and statement ids

`resource type Db` is closed exactly once by `cm_sqlite_close`, by `close()`, a `with` block or the unwind of a cancelled riverflow. The close finalizes every statement of the connection, then calls `sqlite3_close_v2`, so an unfinished write transaction is rolled back and nothing leaks. A `Db` is never Send and lives only in a local, an `Option` or a `Result` (FFI_DESIGN section 18).

A statement is an `Int` id into a table of 64 slots inside the connection: `slot + 64 * generation`. The generation of a slot grows at each finalize, so an id from a finalized statement is `Misuse` and never names the slot's next occupant. A negative, out-of-range or free id is `Misuse` too, so a forged id is a status and never a memory access. The 65th live statement is `Limit`; the table works again after one finalize. Reset (`sqlite_reset`) clears the bindings and the bound bitmap, so rebind every parameter after it.

An unbound parameter reads as NULL: SQLite itself does this and `sqlite_step` keeps that behaviour (the test records it); `sqlite_exec` takes no parameters and refuses any statement with parameters (`sq_param_count_raw > 0`) as `Misuse` after finalizing it. Stepping a statement after it answered done runs it again (SQLite's behaviour: an `INSERT` stepped twice inserts twice); call `sqlite_reset` first to rebind. An id is only meaningful for the connection that made it: another connection that holds a statement in the same slot and generation would run that one (memory-safe, and not detected). `sqlite_unbound` is what a caller uses to refuse such a step. A parameter number that no part of the SQL names (`?5` alone leaves 1 to 4 unnamed) counts as unbound.

## 4. One statement per prepare, and limits

`sqlite_prepare` and `sqlite_exec` take exactly one statement. A trailing `;`, white space and comments after it are fine. A second statement, a text with none (empty or only a comment) or a text with a NUL byte is `Misuse`, and a text the shim refuses as `Misuse` has no effect: SQLite applies a flag PRAGMA (`ignore_check_constraints`, `foreign_keys`, `trusted_schema`, ...) when it prepares the statement, not when it runs it, so the shim never prepares a text it is going to refuse. It reads the text first without preparing it (quotes, comments and semicolons; a `CREATE TRIGGER`, whose body holds semicolons, is let through) and refuses a separator that is followed by anything else. After the prepare it scans what is left of the text the same way. The scans are lexical, not a parser, so they can refuse a rare single statement (a text that starts with `;`, an `EXPLAIN CREATE TRIGGER`, an SQL variable written `$a(;)`), and a text they let through that holds a second statement is still refused after the prepare, and then only a first statement `PRAGMA foreign_keys = ON` (the one write the authorizer of section 5 allows) has already taken effect. A text that SQLite itself rejects at prepare (`Syntax`) used to apply a leading flag PRAGMA before the parser reported the error (`PRAGMA ignore_check_constraints=1 PRAGMA foreign_keys=1`, which has no `;`): the parser applies a flag PRAGMA as it reads it. Since lane 480 the authorizer of section 5 refuses such a PRAGMA at the moment SQLite would apply it, so the text is `Misuse` and has no effect. The lexical scans above cannot see a PRAGMA; the authorizer can. SQL text from an untrusted source is still not a security promise for what a `SELECT` can read or write (lane 337 adds a guard for text a program builds). SQL above 1,048,576 bytes is `Limit` (a text of exactly 1,048,576 bytes is accepted). A bound text or blob above 16,777,216 bytes is `Limit` at bind time (shim `-1004`). A 16,777,216-byte blob binds `Ok`, while its `INSERT` step answers `Err(Limit)` (`SQLITE_TOOBIG`, code 18) because the SQLite row record exceeds `SQLITE_LIMIT_LENGTH` (`16,777,216` bytes, set at open, which bounds the entire encoded row record — header plus every column's payload — rather than only the bound value). In a single-column table (`CREATE TABLE t (b BLOB)`), the 5-byte row record header (a 1-byte header-size varint plus a 4-byte serial-type varint) makes `16,777,211` bytes the measured largest storable cell size under 16,777,216 bytes (`16,777,211` inserts and reads back; `16,777,212` steps `Err(Limit)`). Additional columns reduce the storable cell limit further by their header varints and payloads (for example, in a 2-column table `(a INT, b BLOB)`, a `NULL` first column lowers the largest storable blob to `16,777,210` bytes and `42` lowers it to `16,777,209` bytes). A statement has at most 1,024 parameters (more is SQLite's own `too many SQL variables`, which prepare answers as `Syntax`) and a result at most 2,000 columns (the SQLite default, set explicitly).

## 5. Hardening

Done once per connection, in the shim:

| Setting | Effect |
| --- | --- |
| open flags `NOMUTEX`, `NOFOLLOW`; no URI flag | one thread runs Caiman code and a handle is never Send; a symbolic link in the path is refused (`Io`); `file:` is part of the file's name, not a URI |
| read-only open | `sqlite_open(path, true)` opens with `SQLITE_OPEN_READONLY`; a write is `ReadOnly` |
| extended result codes on | `sqlite_errcode` returns the extended code |
| busy timeout 0 | a locked database answers `Busy` at once; `PRAGMA busy_timeout = 700` is refused by the authorizer below, so SQL text cannot change it |
| `DBCONFIG_DEFENSIVE` on | `writable_schema` cannot change `sqlite_master` (`table sqlite_master may not be modified`) |
| `DBCONFIG_TRUSTED_SCHEMA` off | functions in views and triggers are limited; `PRAGMA trusted_schema = 1` is refused by the authorizer below |
| authorizer (`cm_authorize`, lane 480) | registered once at open; it runs while a statement is compiled, before SQLite applies a PRAGMA, and denies `DETACH`, every `ATTACH` except one with the empty file name (lane 489, below), `CREATE VIRTUAL TABLE` modules other than `fts5` (B-2326), the function `fts3_tokenizer` and every PRAGMA not in the lists below; a denied text is `Misuse` from the prepare (or from the step, for a pragma table-valued function, which prepares its PRAGMA when it runs, and for `VACUUM INTO` a file) and has no effect |
| `DBCONFIG_ENABLE_FTS3_TOKENIZER` off (lane 489, B-1792) | `SQLITE_DBCONFIG_ENABLE_FTS3_TOKENIZER` is forced off (`0`) at open; closes the TEMP-table `DEFAULT` authorizer gap as defense in depth beside the authorizer's name deny |
| `DBCONFIG_DQS_DML`, `DQS_DDL` off | a double-quoted word is only ever an identifier, never a string literal |
| `DBCONFIG_ENABLE_LOAD_EXTENSION` off (extension loading, B-1792) | `SQLITE_DBCONFIG_ENABLE_LOAD_EXTENSION` is forced off (`0`) at open alongside the default; no call enables it, and `load_extension()` answers `not authorized` (`Other`) in both `SELECT` and TEMP-table `DEFAULT` |
| limits | SQL length 1,048,576; cell length 16,777,216; columns 2,000; parameters 1,024 |

The settings are applied once at open, and the authorizer keeps SQL text from changing them. What it allows (names compare without regard to case, with or without a schema prefix such as `main.`):

| Form | PRAGMAs |
| --- | --- |
| any argument (they only report) | `table_info`, `table_xinfo`, `table_list`, `index_list`, `index_info`, `index_xinfo`, `foreign_key_list`, `database_list`, `collation_list`, and the same through the table-valued functions (`SELECT name FROM pragma_table_info('t')`) |
| read form only (no argument) | `user_version`, `schema_version`, `application_id`, `foreign_keys`, `trusted_schema`, `journal_mode`, `encoding`, `page_count`, `page_size`, `freelist_count`, `data_version`, `busy_timeout` |
| write form | `foreign_keys` with the value `1`, `ON`, `TRUE` or `YES` (a hardening direction), nothing else |

Everything else is `Misuse`, in either form: `trusted_schema`, `ignore_check_constraints`, `writable_schema`, `busy_timeout` and `journal_mode` writes (a program that needs WAL waits for a typed open option), `synchronous`, `recursive_triggers`, `cell_size_check`, `wal_checkpoint`, `optimize`, reads of names not listed (`synchronous`, `integrity_check`, `function_list`), a name this shim has never heard of (a pragma a later SQLite adds is denied until a DECISIONS note allows it), `DETACH` (every form) and `ATTACH` of a file, of `:memory:`, of an expression or of a bound parameter (a second database file cannot be opened from SQL text), and `VACUUM INTO` a file (its internal ATTACH carries the target file name, which is a file write). Lane 489 (480a FINDINGS 2 and 4): plain `VACUUM` and `VACUUM main` work, and a file-backed database can be compacted from SQL text: SQLite compiles one `ATTACH ''` while it vacuums (the only authorizer call of a VACUUM that is not a read or a write of its own copy; no DETACH and no PRAGMA), and the authorizer allows an `ATTACH` whose file name is the empty string and nothing else. `ATTACH '' AS t` therefore opens a private temporary database that no name can reach: it holds tables as the main schema does, it is deleted when the connection closes, at most 10 can be attached (`SQLITE_LIMIT_ATTACHED`), and `DETACH` stays denied, so it lives until the connection closes. `VACUUM INTO ''` compacts into such a database and discards it, and makes no file. Two other spellings read as the empty name and are allowed for the same reason (489a FINDING 4): `ATTACH "" AS b` (SQLite reads the double-quoted identifier as the string `''`) and `VACUUM INTO ?1` bound to a text that starts with a NUL byte (read as `''`); neither makes a file. The function `fts3_tokenizer` is `Misuse` from the prepare, by name and without regard to case, wherever the text is compiled (a used CTE, a subquery, a trigger body, a temporary view, an index expression, a generated column or a CHECK; a CTE that the statement never uses is not compiled, so it is not refused): it returns the address of a tokenizer, an 8-byte blob that defeats address-space randomisation, when the name is a bound parameter (`fts3_tokenizer(?1)`, also through `CAST(?1 AS TEXT)`; measured on libsqlite3 3.53.4 with the library switch off, where the literal `'simple'` answers NULL) and in every form on a library where the tokenizer function is enabled. A column `DEFAULT` is not a call the authorizer sees (on a temp table it runs), so the shim also switches the library's tokenizer and extension-loading switches off at open (`SQLITE_DBCONFIG_ENABLE_FTS3_TOKENIZER` and `SQLITE_DBCONFIG_ENABLE_LOAD_EXTENSION`; that a build-time enabled library honours them is unverified). The two-argument form with a bound blob is refused the same way: the library switch does not stop it (on libsqlite3 3.53.4 with the switch off, the unguarded base registered a tokenizer from a bound blob holding an address, 489a FINDING 2), the name deny does. A persistent view or trigger over it is already refused as `Syntax` by `trusted_schema` off before the authorizer runs (a temporary one reaches the authorizer and is `Misuse`), and every other function is allowed. `VACUUM` needs one free attach slot: after ten `ATTACH ''` it answers an SQLite error (status 1, "too many attached databases"), and `DETACH` is denied. A denied `PRAGMA temp.<name>` still opens the empty temp schema before the authorizer runs (480a FINDING 3): no setting, file or row changes. `SELECT * FROM pragma_wal_checkpoint` has no table-valued function to deny: it answers `Syntax` (no such table), as it did before. DECISIONS 117.480 and 117.489 have the alternatives. The authorizer does not make SQL text from an untrusted source safe: a `SELECT` can still read every table of the connection. The hardening and the authorizer protect a program whose SQL text is its own and whose values are bound parameters. The floor is SQLite 3.31.0; `cm_sqlite.c` has `#if SQLITE_VERSION_NUMBER < 3031000` then `#error`. That 3.31.0 is the first release with the trusted-schema switch is from memory (unverified: the header does not date it).

### The TEMP-table `DEFAULT` authorizer gap and SQLite 3.53.4 callable function surface (B-1792)

When SQLite compiles `CREATE TEMP TABLE t (... DEFAULT (fn()))` and then `INSERT INTO t ...` to evaluate the column default, `cm_authorize` receives `SQLITE_CREATE_TEMP_TABLE`, `SQLITE_INSERT`, `SQLITE_READ` and `SQLITE_UPDATE` on `sqlite_temp_master`, but **never receives `SQLITE_FUNCTION`** for expressions inside `DEFAULT (...)`. On persistent schemas (`main`), `SQLITE_DBCONFIG_TRUSTED_SCHEMA = 0` still blocks `SQLITE_DIRECTONLY` functions (`fts3_tokenizer` and `load_extension`) at `INSERT` prepare time with `Syntax` (`unsafe use of fts3_tokenizer()`). On `TEMP` tables, SQLite treats the `temp` schema as trusted (owned by the connection), so `SQLITE_DIRECTONLY` does not stop `DEFAULT (fn())` there. (Other TEMP DDL contexts — `CHECK (...)`, `GENERATED ALWAYS AS (...)`, `CREATE INDEX temp....`, `CREATE TEMP VIEW` and `CREATE TEMP TRIGGER` — do invoke `cm_authorize` with `SQLITE_FUNCTION` and deny `fts3_tokenizer` as `Misuse`.)

Defense-in-depth closes the TEMP-table `DEFAULT` path without a C-side SQL parser:

1. **No bound parameters or subqueries in `DEFAULT (...)`:** SQLite rejects `DEFAULT (fts3_tokenizer(?1))` and `DEFAULT ((SELECT fts3_tokenizer('simple')))` at `CREATE TEMP TABLE` prepare time with `Syntax` (`default value of column [...] is not constant`). Because no parameter can be bound inside `DEFAULT (...)`, `sqlite3_value_frombind` cannot trigger the bound-name path (`fts3_tokenizer(?1)`) that `SELECT` would otherwise allow when `SQLITE_DBCONFIG_ENABLE_FTS3_TOKENIZER` is off.
2. **`SQLITE_DBCONFIG_ENABLE_FTS3_TOKENIZER = 0`:** forced off at `cm_sqlite_open`. With this switch off, 1-arg `fts3_tokenizer(...)` inside a TEMP `DEFAULT` — whether given a literal (`'simple'`), concatenation (`'sim' || 'ple'`), `char(...)` or `CAST('simple' AS TEXT)` — evaluates to `NULL` (or `Other` `unknown tokenizer: ...` for an unknown name) and never returns an 8-byte process address. The 2-arg form (`fts3_tokenizer('mine', zeroblob(8))`) fails at `INSERT` step time with `Other` (`fts3tokenize disabled`).
3. **`SQLITE_DBCONFIG_ENABLE_LOAD_EXTENSION = 0`:** forced off at `cm_sqlite_open`. `load_extension(...)` inside a TEMP `DEFAULT` fails at `INSERT` step time with `Other` (`not authorized`).

Every function exposed by libsqlite3 3.53.4 (`PRAGMA function_list`: 180 entries, 156 distinct names) is accounted for below; no other `SQLITE_DIRECTONLY` function, address-returning function or host-I/O function exists in the library:

| Group | Count | Functions in libsqlite3 3.53.4 |
| --- | --- | --- |
| Math and numeric | 33 | `abs`, `acos`, `acosh`, `asin`, `asinh`, `atan`, `atan2`, `atanh`, `ceil`, `ceiling`, `cos`, `cosh`, `degrees`, `exp`, `floor`, `ln`, `log`, `log10`, `log2`, `mod`, `pi`, `pow`, `power`, `radians`, `random`, `round`, `sign`, `sin`, `sinh`, `sqrt`, `tan`, `tanh`, `trunc` |
| String, formatting and bytes | 26 | `char`, `concat`, `concat_ws`, `format`, `glob`, `hex`, `instr`, `length`, `like`, `lower`, `ltrim`, `octet_length`, `printf`, `quote`, `randomblob`, `replace`, `rtrim`, `substr`, `substring`, `trim`, `unhex`, `unicode`, `unistr`, `unistr_quote`, `upper`, `zeroblob` |
| Date and time | 10 | `current_date`, `current_time`, `current_timestamp`, `date`, `datetime`, `julianday`, `strftime`, `time`, `timediff`, `unixepoch` |
| Conditional, scalar extrema and hints | 12 | `coalesce`, `if`, `ifnull`, `iif`, `likelihood`, `likely`, `max` (scalar), `min` (scalar), `nullif`, `subtype`, `typeof`, `unlikely` |
| JSON and JSONB | 28 | `->`, `->>`, `json`, `json_array`, `json_array_insert`, `json_array_length`, `json_error_position`, `json_extract`, `json_insert`, `json_object`, `json_patch`, `json_pretty`, `json_quote`, `json_remove`, `json_replace`, `json_set`, `json_type`, `json_valid`, `jsonb`, `jsonb_array`, `jsonb_array_insert`, `jsonb_extract`, `jsonb_insert`, `jsonb_object`, `jsonb_patch`, `jsonb_remove`, `jsonb_replace`, `jsonb_set` |
| Connection state and build metadata | 8 | `changes`, `last_insert_rowid`, `sqlite_compileoption_get`, `sqlite_compileoption_used`, `sqlite_log` (no-op: no `SQLITE_CONFIG_LOG` handler registered), `sqlite_source_id`, `sqlite_version`, `total_changes` |
| FTS5 scalar and auxiliary | 12 | `bm25`, `fts5`, `fts5_get_locale`, `fts5_insttoken`, `fts5_locale`, `fts5_source_id`, `highlight`, `match`, `matchinfo`, `offsets`, `optimize`, `snippet` (only `fts5`, `fts5_insttoken`, `fts5_locale`, `fts5_source_id` run outside a `MATCH` context; none returns an address or touches files) |
| Aggregate and window (not valid in `DEFAULT`) | 25 (+2) | `avg`, `count`, `cume_dist`, `dense_rank`, `first_value`, `group_concat`, `json_group_array`, `json_group_object`, `jsonb_group_array`, `jsonb_group_object`, `lag`, `last_value`, `lead`, `median`, `nth_value`, `ntile`, `percent_rank`, `percentile`, `percentile_cont`, `percentile_disc`, `rank`, `row_number`, `string_agg`, `sum`, `total` (plus aggregate overloads of `max`, `min`; all fail in `DEFAULT` with `unknown function`) |
| `SQLITE_DIRECTONLY` (`0x80000`, disabled by `db_config`) | 2 | `fts3_tokenizer` (`SQLITE_DBCONFIG_ENABLE_FTS3_TOKENIZER` = 0), `load_extension` (`SQLITE_DBCONFIG_ENABLE_LOAD_EXTENSION` = 0) |

## 6. Cost, and what runs where

Calls run on the scheduler thread. A statement that scans a large table stalls every riverflow while it runs, and a file-backed database waits on the disk on that thread. Nothing bounds a statement's run time (`sqlite3_progress_handler` needs a callback). The busy timeout of 0 means a lock never adds a wait on top. No performance claim is made; the bench reason code is `not-hot`. FULL_SCOPE 3.2 names F3 (the blocking call) for production use of a file-backed database; F3 cannot carry a handle yet.

The library is the system `libsqlite3` linked dynamically (`[foreign.Sqlite] link = "sqlite3"`). A vendored amalgamation is the owner's choice (B-732): only the manifest's `c_sources` line would change (`sqlite3.c` added) and the lock file of lane 340 would pin its hash.

## 7. An application, run by a test

`prototype/tests/sqlite_ffi/app/main.cm`

```
import std.sqlite.sqlite;

fn must(what: Str, r: Result[SqlError, Unit]) {
    match r {
        Ok(u) => { },
        Err(e) => print("failed:", what),
    }
}

fn add_person(db: borrow Db, st: Int, id: Int, name: Str, score: Float) with Foreign[Sqlite] {
    discard sqlite_reset(db, st);
    must("bind id", sqlite_bind_int(db, st, 1, id));
    must("bind name", sqlite_bind_text(db, st, 2, name));
    must("bind score", sqlite_bind_float(db, st, 3, score));
    match sqlite_step(db, st) {
        Ok(row) => print("inserted", id, "changes", sqlite_changes(db)),
        Err(e) => print("insert failed"),
    }
}

fn print_row(db: borrow Db, st: Int) with Foreign[Sqlite] {
    match sqlite_col_text(db, st, 1) {
        Ok(name) => print("row", sqlite_col_int(db, st, 0), name, sqlite_col_float(db, st, 2)),
        Err(e) => print("row with a name that is not UTF-8"),
    }
}

fn list_people(db: borrow Db) with Foreign[Sqlite] {
    match sqlite_prepare(db, "SELECT id, name, score FROM person ORDER BY id") {
        Ok(st) => {
            var more = true;
            while more {
                match sqlite_step(db, st) {
                    Ok(row) => {
                        if row { print_row(db, st); } else { more = false; }
                    },
                    Err(e) => { print("step failed"); more = false; },
                }
            }
            discard sqlite_finalize(db, st);
        },
        Err(e) => print("prepare failed"),
    }
}

fn work(db: borrow Db) with Foreign[Sqlite] {
    match sqlite_exec(db, "CREATE TABLE person (id INTEGER PRIMARY KEY, name TEXT NOT NULL, score REAL)") {
        Ok(n) => print("created"),
        Err(e) => print("create failed"),
    }
    match sqlite_prepare(db, "INSERT INTO person (id, name, score) VALUES (?1, ?2, ?3)") {
        Ok(st) => {
            add_person(db, st, 1, "Robert'); DROP TABLE person;--", 2.5);
            add_person(db, st, 2, "Zoë", 0.25);
            add_person(db, st, 1, "duplicate", 0.0);
            print("extended code of the last failure", sqlite_errcode(db));
            discard sqlite_finalize(db, st);
        },
        Err(e) => print("prepare failed"),
    }
    list_people(db);
}

pub fn main() with Foreign[Sqlite] {
    match sqlite_open(":memory:", false) {
        Ok(db) => {
            work(db);
            discard db.close();
        },
        Err(e) => print("open failed"),
    }
    print("connections still open", sqlite_live());
}
```

`prototype/tests/sqlite_ffi/app/main.expected`

```
created
inserted 1 changes 1
inserted 2 changes 1
insert failed
extended code of the last failure 1555
row 1 Robert'); DROP TABLE person;-- 2.5
row 2 Zoë 0.25
connections still open 0
```

The row with the text `Robert'); DROP TABLE person;--` is inserted through a bound parameter: the table survives and the text reads back verbatim. The duplicate key is `Err(Constraint)` with extended code 1555.

## 8. How to run the tests

```
cd prototype
cargo test --test sqlite_ffi lifetime    # C1: handles, statement ids, resources, ASan and UBSan
cargo test --test sqlite_ffi model       # C2: 5,000 seeded operations against Python's sqlite3 module, hand-written cells
cargo test --test sqlite_ffi errors      # C3: statuses, extended codes, busy, read-only, hardening
cargo test --test sqlite_ffi inert       # C4: 40 injection payloads as bound parameters and as spliced text
cargo test --test sqlite_ffi scope       # C5: the audit, the shim's SQLite functions, the manifests, this application
```

The sanitized lifetime run sets `ASAN_OPTIONS=detect_leaks=1:quarantine_size_mb=0:thread_local_quarantine_size_kb=0:malloc_context_size=2:detect_stack_use_after_return=0`. The first three stop ASan's bookkeeping from showing up as growth of the process high-water mark (the default 256 MiB quarantine of freed blocks alone adds hundreds of MiB). The last turns off ASan's fake stack for stack-use-after-return, which grows by about 3.3 MiB while the program warms up and is the whole difference from the plain build; overflow checks stay on, and leak detection stays on because `malloc_context_size` is 2 (0 would silence it; a connection leaked on purpose is reported under these options; use-after-free reports are weaker with the quarantine at 0, so a second sanitized run uses `detect_leaks=1` alone and asserts only that nothing is reported). With these options `VmHWM` grows 84 to 144 KiB between cycle 500 and cycle 10,000 and 0 KiB between 10,000 and 20,000; the plain build grows 160 KiB, and both are held to the goal's 2 MiB bound. The oracle is Python's `sqlite3` module, which uses the same shared library here, so the model test checks the binding (types, NULL, bind order, rows, rowids, change counts), not SQLite. The `sqlite3` command on the PATH of the test host is a different build and is not used. Without `python3` the oracle checks print SKIP and the test process exits 77. The sanitized builds are `gcc -O0 -fsanitize=address,undefined` with leak detection.

## 9. What is not built

An SQL parser, executor or engine; typed rows and a guard against SQL assembled from text (lane 337); PostgreSQL (lane 338); a connection pool; transactions as a typed region (`BEGIN` and `COMMIT` are two statements, and a riverflow cancelled between them leaves the transaction to the close, which rolls it back); a bound on a statement's run time; user-defined SQL functions and collations (they need callbacks); extension loading; a blocking-call (F3) path for a handle; Windows and macOS paths (B-1002); a vendored library (B-732); a benchmark.
