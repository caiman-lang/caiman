/* Lane 336 (DECISIONS 117.336; docs/spec/STD_SQLITE.md; docs/design/SQL_CLIENT_DESIGN.md; FFI_DESIGN section 18, D3): the shim between
   the Caiman wrappers of sqlite.cm and the system libsqlite3.

   One connection record per `Db` handle. The record owns the sqlite3 connection and a table of 64 statement slots. A statement
   is an Int id: slot + 64 * generation, where the generation of a slot grows at each finalize, so an id of a finalized statement
   is refused (-1002) and never names the slot's next occupant. Every id is checked, so a forged, negative or stale id is a
   status and never a memory access.

   Results: a value >= 0 (a count, an id, an SQLite primary result code 0, 100 or 101), or a negative status. A negative status
   from SQLite is minus its primary code (-1 to -255; the extended code is read with cm_sqlite_errcode). A negative status
   of this file is <= -1000:
     -1000 the statement table is full (64 live statements) or a statement has more than 1,024 parameters
     -1001 a size above INT_MAX
     -1002 a stale, negative or out-of-range statement id
     -1003 misuse: more than one statement in the text, or no statement in it
     -1004 a text, blob or cell above 16,777,216 bytes
     -1005 a column read with no current row
     -1006 a column or parameter index outside the statement
   Nothing here keeps a pointer past a call, and every text or blob that crosses is copied (with SQLITE_TRANSIENT on the way in,
   into the caller's buffer on the way out). The only global state is two counters and the status of the last open.

   Lane 480 (DECISIONS 117.480): every connection carries an authorizer (cm_authorize) that runs while a statement is compiled, before
   SQLite applies a PRAGMA. It denies ATTACH, DETACH and every PRAGMA that is not on a short list, so SQL text cannot change the
   settings of the open or add a database file. A denied prepare, or a denied step (a pragma table-valued function prepares its PRAGMA
   when it runs), answers -1003 and has no effect.

   Lane 489 (DECISIONS 117.489): the authorizer also denies the function fts3_tokenizer by name (it returns an address of the process), and
   allows the one ATTACH whose file name is the empty string, which plain VACUUM compiles to build its copy (a private temporary database);
   VACUUM INTO a file, every other ATTACH and every DETACH stay denied. */
#include <limits.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sqlite3.h>

/* The first release with SQLITE_DBCONFIG_TRUSTED_SCHEMA (and SQLITE_OPEN_NOFOLLOW) is 3.31.0 (from memory: the header does not
   state it). A library older than the floor is a build error, not a run-time surprise. */
#if SQLITE_VERSION_NUMBER < 3031000
#error "std/sqlite needs SQLite 3.31.0 or later"
#endif

#define CM_SLOTS 64
#define CM_MAX_PARAMS 1024
#define CM_MAX_SQL 1048576
#define CM_MAX_CELL 16777216
#define CM_MAX_COLUMNS 2000

#define CM_E_FULL (-1000)
#define CM_E_SIZE (-1001)
#define CM_E_STALE (-1002)
#define CM_E_MISUSE (-1003)
#define CM_E_CELL (-1004)
#define CM_E_NOROW (-1005)
#define CM_E_INDEX (-1006)

typedef struct {
    sqlite3_stmt *st;                       /* NULL when the slot is free */
    int64_t gen;                            /* grows at each finalize */
    int nparams;
    int row;                                /* 1 while the last step answered SQLITE_ROW */
    uint8_t bound[CM_MAX_PARAMS / 8];       /* bit (i-1) set when parameter i was bound since the last reset */
} cm_slot;

typedef struct {
    sqlite3 *db;
    int denied;                             /* set by cm_authorize when it refuses an action; cleared before each prepare and step */
    cm_slot slot[CM_SLOTS];
} cm_conn;

static int64_t cm_live = 0;
static int64_t cm_closed = 0;
static int64_t cm_open_rc = 0;

static int64_t neg(int rc) { return -(int64_t)(rc & 0xff); }

/* The slot an id names, or NULL when the id is negative, out of range, free or of an older generation. */
static cm_slot *slot_of(void *h, int64_t id) {
    cm_conn *c = (cm_conn *)h;
    if (id < 0) return NULL;
    cm_slot *s = &c->slot[id % CM_SLOTS];
    if (!s->st || s->gen != id / CM_SLOTS) return NULL;
    return s;
}

static void finalize_slot(cm_slot *s) {
    sqlite3_finalize(s->st);
    s->st = NULL;
    s->gen++;
    s->nparams = 0;
    s->row = 0;
    memset(s->bound, 0, sizeof s->bound);
}

/* ---- the authorizer (lane 480) ---- */

/* PRAGMAs that only report: allowed with any argument (`PRAGMA table_info(t)` and the table-valued `pragma_table_info('t')`). */
static const char *const pragma_any_form[] = {
    "table_info", "table_xinfo", "table_list", "index_list", "index_info", "index_xinfo", "foreign_key_list", "database_list", "collation_list",
};

/* PRAGMAs allowed only to read a value (no argument): a write form would change a setting or the file. */
static const char *const pragma_read_only[] = {
    "user_version", "schema_version", "application_id", "foreign_keys", "trusted_schema", "journal_mode", "encoding", "page_count",
    "page_size", "freelist_count", "data_version", "busy_timeout",
};

static int name_in(const char *name, const char *const *list, size_t n) {
    for (size_t i = 0; i < n; i++) if (sqlite3_stricmp(name, list[i]) == 0) return 1;
    return 0;
}

/* The authorizer callback, registered once in cm_sqlite_open: a1 is the pragma name and a2 its argument (NULL for the read form) when the action is
   SQLITE_PRAGMA. SQLITE_DENY makes the prepare fail with SQLITE_AUTH; `denied` lets the callers answer Misuse even when SQLite then
   reports a syntax error (`PRAGMA ignore_check_constraints=1 PRAGMA foreign_keys=1`) or the denial happens at step time. */
static int cm_authorize(void *ud, int action, const char *a1, const char *a2, const char *a3, const char *a4) {
    (void)a3; (void)a4;
    cm_conn *c = (cm_conn *)ud;
    /* Lane 489 (480a FINDING 2): the one ATTACH that is allowed names the empty file (a1 non-NULL and empty): a private temporary database that no
       name can reach. Plain VACUUM compiles exactly that statement while it compacts; no DETACH and no PRAGMA reaches the authorizer. A NULL
       name (an expression or a bound parameter), :memory: and every file name stay denied, so VACUUM INTO a file (its ATTACH carries the file) does too. */
    if (action == SQLITE_ATTACH && a1 && a1[0] == 0) return SQLITE_OK;
    if (action == SQLITE_ATTACH || action == SQLITE_DETACH) { c->denied = 1; return SQLITE_DENY; }
    /* Lane 489 (480a FINDING 4) + B-1792: fts3_tokenizer returns the address of a tokenizer (an 8-byte blob) when its name argument is a bound
       parameter (measured on libsqlite3 3.53.4 with the tokenizer switch off; the literal 'simple' answers NULL there), and always where the library
       enables the function, so it is denied by name, in any case, wherever the text is compiled. A column DEFAULT (...) does not invoke
       SQLITE_FUNCTION in the authorizer (and on a TEMP table, TRUSTED_SCHEMA=0 does not block SQLITE_DIRECTONLY functions), so cm_sqlite_open also
       forces both SQLITE_DBCONFIG_ENABLE_FTS3_TOKENIZER=0 and SQLITE_DBCONFIG_ENABLE_LOAD_EXTENSION=0; because SQLite forbids bound parameters and
       subqueries in DEFAULT (...), sqlite3_value_frombind cannot trigger the bound-name path there. Every other function stays allowed. */
    if (action == SQLITE_FUNCTION) {
        if (a2 && sqlite3_stricmp(a2, "fts3_tokenizer") == 0) { c->denied = 1; return SQLITE_DENY; }
        return SQLITE_OK;
    }
    /* B-2326 (RT3-16): allow-list fts5 only on CREATE VIRTUAL TABLE and deny other virtual table modules. */
    if (action == SQLITE_CREATE_VTABLE
#ifdef SQLITE_CREATE_TEMP_VTABLE
        || action == SQLITE_CREATE_TEMP_VTABLE
#endif
    ) {
        if (a2 && sqlite3_stricmp(a2, "fts5") == 0) return SQLITE_OK;
        c->denied = 1;
        return SQLITE_DENY;
    }
    if (action != SQLITE_PRAGMA) return SQLITE_OK;
    if (a1) {
        if (name_in(a1, pragma_any_form, sizeof pragma_any_form / sizeof *pragma_any_form)) return SQLITE_OK;
        if (!a2 && name_in(a1, pragma_read_only, sizeof pragma_read_only / sizeof *pragma_read_only)) return SQLITE_OK;
        /* the one write form: foreign_keys switched on (a hardening direction) */
        if (a2 && sqlite3_stricmp(a1, "foreign_keys") == 0 &&
            (strcmp(a2, "1") == 0 || sqlite3_stricmp(a2, "on") == 0 || sqlite3_stricmp(a2, "true") == 0 || sqlite3_stricmp(a2, "yes") == 0)) return SQLITE_OK;
    }
    c->denied = 1;
    return SQLITE_DENY;
}

/* ---- open and close ---- */

void *cm_sqlite_open(const char *path, size_t n, int64_t read_only) {
    cm_open_rc = SQLITE_OK;
    if (n > (size_t)INT_MAX || (n > 0 && memchr(path, 0, n))) { cm_open_rc = SQLITE_MISUSE; return NULL; }
    char *p = (char *)malloc(n + 1);
    if (!p) { cm_open_rc = SQLITE_NOMEM; return NULL; }
    if (n) memcpy(p, path, n);
    p[n] = 0;
    cm_conn *c = (cm_conn *)calloc(1, sizeof(cm_conn));
    if (!c) { free(p); cm_open_rc = SQLITE_NOMEM; return NULL; }
    /* No URI flag: a path is a path. NOMUTEX: one thread runs Caiman code and a handle is never Send. */
    int flags = (read_only ? SQLITE_OPEN_READONLY : (SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE)) | SQLITE_OPEN_NOMUTEX | SQLITE_OPEN_NOFOLLOW;
    int rc = sqlite3_open_v2(p, &c->db, flags, NULL);
    free(p);
    if (rc == SQLITE_OK) {
        int out = 0;
        sqlite3_extended_result_codes(c->db, 1);
        sqlite3_busy_timeout(c->db, 0);   /* a locked database answers Busy at once; SQLite never sleeps inside a call */
        if (sqlite3_db_config(c->db, SQLITE_DBCONFIG_DEFENSIVE, 1, &out) != SQLITE_OK) rc = SQLITE_MISUSE;
        else if (sqlite3_db_config(c->db, SQLITE_DBCONFIG_TRUSTED_SCHEMA, 0, &out) != SQLITE_OK) rc = SQLITE_MISUSE;
        else if (sqlite3_db_config(c->db, SQLITE_DBCONFIG_DQS_DML, 0, &out) != SQLITE_OK) rc = SQLITE_MISUSE;
        else if (sqlite3_db_config(c->db, SQLITE_DBCONFIG_DQS_DDL, 0, &out) != SQLITE_OK) rc = SQLITE_MISUSE;
        else if (sqlite3_db_config(c->db, SQLITE_DBCONFIG_ENABLE_FTS3_TOKENIZER, 0, &out) != SQLITE_OK) rc = SQLITE_MISUSE;   /* lane 489: the library switch, off; closes TEMP-table DEFAULT alongside the authorizer's name deny */
        else if (sqlite3_db_config(c->db, SQLITE_DBCONFIG_ENABLE_LOAD_EXTENSION, 0, &out) != SQLITE_OK) rc = SQLITE_MISUSE; /* B-1792: defense in depth for TEMP-table DEFAULT */
        else if (sqlite3_set_authorizer(c->db, cm_authorize, c) != SQLITE_OK) rc = SQLITE_MISUSE;
        sqlite3_limit(c->db, SQLITE_LIMIT_SQL_LENGTH, CM_MAX_SQL);
        sqlite3_limit(c->db, SQLITE_LIMIT_LENGTH, CM_MAX_CELL);
        sqlite3_limit(c->db, SQLITE_LIMIT_COLUMN, CM_MAX_COLUMNS);
        sqlite3_limit(c->db, SQLITE_LIMIT_VARIABLE_NUMBER, CM_MAX_PARAMS);
    }
    if (rc != SQLITE_OK) {
        cm_open_rc = rc & 0xff;
        sqlite3_close_v2(c->db);          /* a failed open still returns a connection to release (NULL is allowed) */
        free(c);
        return NULL;
    }
    cm_live++;
    return c;
}

/* The primary result code of the last cm_sqlite_open (0 when it succeeded). */
int64_t cm_sqlite_open_status(void) { return cm_open_rc; }

/* Finalizes every statement, then closes the connection (close_v2) and frees the record. An unfinished write transaction is
   rolled back by the close. Called once by Caiman (close(), a with block or the unwind of a cancelled riverflow). */
void cm_sqlite_close(void *h) {
    cm_conn *c = (cm_conn *)h;
    for (int i = 0; i < CM_SLOTS; i++) if (c->slot[i].st) finalize_slot(&c->slot[i]);
    sqlite3_close_v2(c->db);
    free(c);
    cm_live--;
    cm_closed++;
}

int64_t cm_sqlite_live(void) { return cm_live; }
int64_t cm_sqlite_closed(void) { return cm_closed; }

/* ---- prepare and finalize ---- */

/* ---- text scanning (never prepares anything) ---- */

static int is_space(char c) { return c == ' ' || c == '\t' || c == '\n' || c == '\r' || c == '\f' || c == '\v'; }

/* Skips white space, semicolons and comments from p; returns where the first other character is (the end when there is none). An
   unterminated block comment runs to the end, as it does for SQLite. */
static const char *skip_blank(const char *p, const char *end, int skip_semicolons) {
    while (p < end) {
        if (is_space(*p) || (skip_semicolons && *p == ';')) p++;
        else if (p + 1 < end && p[0] == '-' && p[1] == '-') { while (p < end && *p != '\n') p++; }
        else if (p + 1 < end && p[0] == '/' && p[1] == '*') {
            p += 2;
            while (p < end && !(p + 1 < end && p[0] == '*' && p[1] == '/')) p++;
            p = (p < end) ? p + 2 : end;
        } else break;
    }
    return p;
}

/* After the first statement nothing may follow but white space, semicolons and comments. */
static int tail_is_empty(const char *tail) {
    if (!tail) return 1;
    return *skip_blank(tail, tail + strlen(tail), 1) == 0;
}

static int word_is(const char *p, const char *end, const char *w) {
    size_t n = strlen(w);
    if ((size_t)(end - p) < n) return 0;
    for (size_t i = 0; i < n; i++) if ((p[i] | 0x20) != w[i]) return 0;
    return (size_t)(end - p) == n || !((p[n] >= 'a' && p[n] <= 'z') || (p[n] >= 'A' && p[n] <= 'Z') || (p[n] >= '0' && p[n] <= '9') || p[n] == '_');
}

/* True when the text, read without preparing it, has a statement separator followed by something other than blanks, outside quotes
   and comments, and is not a CREATE TRIGGER (whose body holds semicolons of its own; the tail check after the prepare covers that
   case). This runs BEFORE the prepare because preparing a flag PRAGMA (ignore_check_constraints, foreign_keys, ...) applies it at
   once, so a first statement of a refused text would still take effect. A miss here is caught by tail_is_empty after the prepare. */
static int has_second_statement(const char *sql, size_t n) {
    const char *p = skip_blank(sql, sql + n, 0);
    const char *end = sql + n;
    if (word_is(p, end, "create")) {
        const char *q = skip_blank(p + 6, end, 0);
        if (word_is(q, end, "temp") || word_is(q, end, "temporary")) q = skip_blank(q + (word_is(q, end, "temp") ? 4 : 9), end, 0);
        if (word_is(q, end, "trigger")) return 0;
    }
    int seen = 0;
    while (p < end) {
        char c = *p;
        if (c == '\'' || c == '"' || c == '`' || c == '[') {
            char close = (c == '[') ? ']' : c;
            if (seen) return 1;
            p++;
            while (p < end) {
                if (*p == close) { if (close != ']' && p + 1 < end && p[1] == close) { p += 2; continue; } break; }
                p++;
            }
            if (p < end) p++;
        } else if (c == ';') {
            seen = 1;
            p = skip_blank(p + 1, end, 1);
        } else if (is_space(c) || (c == '-' && p + 1 < end && p[1] == '-') || (c == '/' && p + 1 < end && p[1] == '*')) {
            p = skip_blank(p, end, 0);
        } else {
            if (seen) return 1;
            p++;
        }
    }
    return 0;
}


/* The id of the new statement, or a negative status. The text must hold exactly one statement (a trailing `;`, whitespace and
   comments are fine); a second statement or none is -1003 and nothing is kept. */
int64_t cm_sqlite_prepare(void *h, const char *sql, size_t n) {
    cm_conn *c = (cm_conn *)h;
    int free_slot = -1;
    for (int i = 0; i < CM_SLOTS; i++) if (!c->slot[i].st) { free_slot = i; break; }
    if (free_slot < 0) return CM_E_FULL;
    if (n > (size_t)INT_MAX - 1) return CM_E_SIZE;
    if (n > CM_MAX_SQL) return neg(SQLITE_TOOBIG);
    if (n && memchr(sql, 0, n)) return CM_E_MISUSE;   /* SQLite would stop reading at the NUL and ignore the rest */
    if (has_second_statement(sql, n)) return CM_E_MISUSE;
    char *p = (char *)malloc(n + 1);
    if (!p) return neg(SQLITE_NOMEM);
    if (n) memcpy(p, sql, n);
    p[n] = 0;
    sqlite3_stmt *st = NULL;
    const char *tail = NULL;
    c->denied = 0;
    int rc = sqlite3_prepare_v2(c->db, p, (int)n + 1, &st, &tail);
    int64_t result;
    if (rc != SQLITE_OK) {
        result = c->denied ? CM_E_MISUSE : neg(rc);   /* a text the authorizer refused is Misuse whatever else SQLite reported */
    } else if (!st) {
        result = CM_E_MISUSE;             /* empty text, or only comments */
    } else {
        /* Anything left after the first statement must be empty: white space, semicolons and comments. The tail is scanned and never
           prepared: preparing a statement applies a flag PRAGMA (ignore_check_constraints, foreign_keys, trusted_schema, ...) at
           once, so a refused second statement would still take effect. */
        if (!tail_is_empty(tail)) {
            result = CM_E_MISUSE;
        } else {
            int np = sqlite3_bind_parameter_count(st);
            if (np > CM_MAX_PARAMS) {
                result = CM_E_FULL;
            } else {
                cm_slot *s = &c->slot[free_slot];
                s->st = st;
                s->nparams = np;
                s->row = 0;
                memset(s->bound, 0, sizeof s->bound);
                st = NULL;
                result = (int64_t)free_slot + (int64_t)CM_SLOTS * s->gen;
            }
        }
    }
    if (st) sqlite3_finalize(st);
    free(p);
    return result;
}

/* Releases the statement whatever its last step answered; 0, or -1002 for an id that names nothing. */
int64_t cm_sqlite_finalize(void *h, int64_t id) {
    cm_slot *s = slot_of(h, id);
    if (!s) return CM_E_STALE;
    finalize_slot(s);
    return 0;
}

/* ---- bind ---- */

static cm_slot *bind_slot(void *h, int64_t id, int64_t i, int64_t *status) {
    cm_slot *s = slot_of(h, id);
    if (!s) { *status = CM_E_STALE; return NULL; }
    if (i < 1 || i > s->nparams) { *status = SQLITE_RANGE; return NULL; }
    return s;
}

static int64_t mark_bound(cm_slot *s, int64_t i, int rc) {
    if (rc == SQLITE_OK) s->bound[(i - 1) / 8] |= (uint8_t)(1u << ((i - 1) % 8));
    return rc & 0xff;
}

int64_t cm_sqlite_bind_int(void *h, int64_t id, int64_t i, int64_t v) {
    int64_t st; cm_slot *s = bind_slot(h, id, i, &st); if (!s) return st;
    return mark_bound(s, i, sqlite3_bind_int64(s->st, (int)i, v));
}

int64_t cm_sqlite_bind_float(void *h, int64_t id, int64_t i, double v) {
    int64_t st; cm_slot *s = bind_slot(h, id, i, &st); if (!s) return st;
    return mark_bound(s, i, sqlite3_bind_double(s->st, (int)i, v));   /* NaN is stored as NULL by SQLite */
}

int64_t cm_sqlite_bind_null(void *h, int64_t id, int64_t i) {
    int64_t st; cm_slot *s = bind_slot(h, id, i, &st); if (!s) return st;
    return mark_bound(s, i, sqlite3_bind_null(s->st, (int)i));
}

int64_t cm_sqlite_bind_text(void *h, int64_t id, int64_t i, const char *t, size_t n) {
    int64_t st; cm_slot *s = bind_slot(h, id, i, &st); if (!s) return st;
    if (n > (size_t)INT_MAX) return CM_E_SIZE;
    if (n > CM_MAX_CELL) return CM_E_CELL;
    if (n == 0) t = "";                   /* a NULL pointer would bind NULL, not the empty text */
    return mark_bound(s, i, sqlite3_bind_text(s->st, (int)i, t, (int)n, SQLITE_TRANSIENT));
}

int64_t cm_sqlite_bind_blob(void *h, int64_t id, int64_t i, const uint8_t *b, size_t n) {
    int64_t st; cm_slot *s = bind_slot(h, id, i, &st); if (!s) return st;
    if (n > (size_t)INT_MAX) return CM_E_SIZE;
    if (n > CM_MAX_CELL) return CM_E_CELL;
    if (n == 0) return mark_bound(s, i, sqlite3_bind_zeroblob(s->st, (int)i, 0));   /* an empty blob, not NULL */
    return mark_bound(s, i, sqlite3_bind_blob(s->st, (int)i, b, (int)n, SQLITE_TRANSIENT));
}

int64_t cm_sqlite_param_count(void *h, int64_t id) {
    cm_slot *s = slot_of(h, id);
    return s ? s->nparams : CM_E_STALE;
}

/* The first 1-based parameter index not bound since the last reset; 0 when all are; -1002 for a bad id. */
int64_t cm_sqlite_unbound(void *h, int64_t id) {
    cm_slot *s = slot_of(h, id);
    if (!s) return CM_E_STALE;
    for (int i = 1; i <= s->nparams; i++) if (!(s->bound[(i - 1) / 8] & (1u << ((i - 1) % 8)))) return i;
    return 0;
}

/* ---- step and reset ---- */

/* 100 (a row is ready), 101 (done), another primary result code, or a negative status. */
int64_t cm_sqlite_step(void *h, int64_t id) {
    cm_slot *s = slot_of(h, id);
    if (!s) return CM_E_STALE;
    cm_conn *c = (cm_conn *)h;
    c->denied = 0;
    int rc = sqlite3_step(s->st);
    s->row = (rc == SQLITE_ROW);
    if (rc != SQLITE_ROW && rc != SQLITE_DONE && c->denied) return CM_E_MISUSE;   /* a pragma table-valued function refused at step time */
    return rc & 0xff;
}

/* Resets the statement, clears its bindings and the bound bitmap. 0, or -1002. The error of the previous step is not
   reported again. */
int64_t cm_sqlite_reset(void *h, int64_t id) {
    cm_slot *s = slot_of(h, id);
    if (!s) return CM_E_STALE;
    sqlite3_reset(s->st);
    sqlite3_clear_bindings(s->st);
    memset(s->bound, 0, sizeof s->bound);
    s->row = 0;
    return 0;
}

/* ---- columns ---- */

int64_t cm_sqlite_columns(void *h, int64_t id) {
    cm_slot *s = slot_of(h, id);
    return s ? sqlite3_column_count(s->st) : CM_E_STALE;
}

/* The slot when a row is ready and the column index is inside it; otherwise NULL and a status. */
static cm_slot *cell_slot(void *h, int64_t id, int64_t i, int64_t *status) {
    cm_slot *s = slot_of(h, id);
    if (!s) { *status = CM_E_STALE; return NULL; }
    if (!s->row) { *status = CM_E_NOROW; return NULL; }
    if (i < 0 || i >= sqlite3_column_count(s->st)) { *status = CM_E_INDEX; return NULL; }
    return s;
}

/* 1 integer, 2 float, 3 text, 4 blob, 5 null. Read the type before the length or the bytes: they may convert the cell. */
int64_t cm_sqlite_col_type(void *h, int64_t id, int64_t i) {
    int64_t st; cm_slot *s = cell_slot(h, id, i, &st); if (!s) return st;
    return sqlite3_column_type(s->st, (int)i);
}

int64_t cm_sqlite_col_int(void *h, int64_t id, int64_t i) {
    int64_t st; cm_slot *s = cell_slot(h, id, i, &st); if (!s) return 0;
    return sqlite3_column_int64(s->st, (int)i);
}

double cm_sqlite_col_float(void *h, int64_t id, int64_t i) {
    int64_t st; cm_slot *s = cell_slot(h, id, i, &st); if (!s) return 0.0;
    return sqlite3_column_double(s->st, (int)i);
}

/* The byte length of the cell as stored (the blob view: no text conversion of a text cell), or a negative status. */
int64_t cm_sqlite_col_len(void *h, int64_t id, int64_t i) {
    int64_t st; cm_slot *s = cell_slot(h, id, i, &st); if (!s) return st;
    (void)sqlite3_column_blob(s->st, (int)i);
    int n = sqlite3_column_bytes(s->st, (int)i);
    if (n < 0) return 0;
    if (n > CM_MAX_CELL) return CM_E_CELL;
    return n;
}

/* Copies the cell's bytes into buf, at most cap of them, and returns the number copied. */
int64_t cm_sqlite_col_copy(void *h, int64_t id, int64_t i, uint8_t *buf, size_t cap) {
    int64_t st; cm_slot *s = cell_slot(h, id, i, &st); if (!s) return st;
    const void *p = sqlite3_column_blob(s->st, (int)i);
    int n = sqlite3_column_bytes(s->st, (int)i);
    if (!p || n <= 0 || cap == 0) return 0;     /* an empty Bytes can arrive as a null pointer: memcpy takes none */
    if ((size_t)n > cap) n = (int)cap;
    memcpy(buf, p, (size_t)n);
    return n;
}

int64_t cm_sqlite_col_name_len(void *h, int64_t id, int64_t i) {
    cm_slot *s = slot_of(h, id);
    if (!s) return CM_E_STALE;
    if (i < 0 || i >= sqlite3_column_count(s->st)) return CM_E_INDEX;
    const char *p = sqlite3_column_name(s->st, (int)i);
    return p ? (int64_t)strlen(p) : 0;
}

int64_t cm_sqlite_col_name_copy(void *h, int64_t id, int64_t i, uint8_t *buf, size_t cap) {
    cm_slot *s = slot_of(h, id);
    if (!s) return CM_E_STALE;
    if (i < 0 || i >= sqlite3_column_count(s->st)) return CM_E_INDEX;
    const char *p = sqlite3_column_name(s->st, (int)i);
    if (!p) return 0;
    size_t n = strlen(p);
    if (n > cap) n = cap;
    if (n == 0) return 0;
    memcpy(buf, p, n);
    return (int64_t)n;
}

/* ---- connection state ---- */

int64_t cm_sqlite_errcode(void *h) { return sqlite3_extended_errcode(((cm_conn *)h)->db); }
int64_t cm_sqlite_changes(void *h) {
#if SQLITE_VERSION_NUMBER >= 3037000
    return (int64_t)sqlite3_changes64(((cm_conn *)h)->db);
#else
    return sqlite3_changes(((cm_conn *)h)->db);
#endif
}
int64_t cm_sqlite_total_changes(void *h) {
#if SQLITE_VERSION_NUMBER >= 3037000
    return (int64_t)sqlite3_total_changes64(((cm_conn *)h)->db);
#else
    return sqlite3_total_changes(((cm_conn *)h)->db);
#endif
}
int64_t cm_sqlite_last_rowid(void *h) { return sqlite3_last_insert_rowid(((cm_conn *)h)->db); }

int64_t cm_sqlite_errmsg_len(void *h) {
    const char *p = sqlite3_errmsg(((cm_conn *)h)->db);
    return p ? (int64_t)strlen(p) : 0;
}

int64_t cm_sqlite_errmsg_copy(void *h, uint8_t *buf, size_t cap) {
    const char *p = sqlite3_errmsg(((cm_conn *)h)->db);
    if (!p) return 0;
    size_t n = strlen(p);
    if (n > cap) n = cap;
    if (n == 0) return 0;
    memcpy(buf, p, n);
    return (int64_t)n;
}
