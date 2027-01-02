# PostgreSQL fenced transactions, CQRS and outbox failover

Status: current
Area: operations
Covers: std/postgres/postgres.cm, std/postgres/fenced.cm, std/postgres/migrations.sql, std/cqrs_pg/pg_store.cm, std/cqrs_pg/outbox.cm, std/cqrs_pg/migrations.sql, docs/spec/STD_POSTGRES.md, docs/spec/STD_CQRS.md

Move the writer of an event store to another process without a split brain, and keep the transactional outbox draining. `pg_fenced_tx` refuses a transaction whose epoch is lower than the epoch stored in `caiman_fence`, and `std/cqrs_pg` writes the event, the outbox row and the projection checkpoint in one fenced transaction.

## When to use

- A writer process must be replaced, moved or restarted while clients keep writing.
- An incident showed two writers, a duplicated event or an outbox row that never published.
- A projection checkpoint must be advanced without losing an event.

## Preconditions

- A PostgreSQL server reachable from the writer, and a client to apply the two migration files.
- The fence row exists: `caiman_fence` is updated, never inserted, so a missing row makes every fenced transaction fail with `PgError::Fenced`.
- Each writer has its own epoch, higher than every epoch used before it.
- The relay process can reach the broker for `std/kafkanet`.

## Steps

### 1. Apply the schema

`std/postgres/migrations.sql` creates the fence and idempotency tables; `std/cqrs_pg/migrations.sql` creates the event store, the outbox and the checkpoint table, and requires the first file. Apply both with your own migration runner, then seed the fence row for each writer:

```text
INSERT INTO caiman_fence (fence_key, epoch) VALUES ('ledger-writer', 0) ON CONFLICT (fence_key) DO NOTHING;
```

The event store is `caiman_events(stream_id, version, event_type, schema_ver, payload, fencing_epoch)` with primary key `(stream_id, version)`. The outbox is `caiman_outbox(seq, topic, partition_key, event_type, schema_ver, payload, producer_id, producer_epoch, published)`. The checkpoint table is `caiman_proj_ckpt(projector_id, partition_id, last_offset, fencing_epoch)`.

### 2. Write with a fenced transaction

<!-- caiman-check: run $CAIMAN check $PROG -->
```caiman
import std.data;
import std.io;
import std.classified;
import std.postgres.postgres;
import std.postgres.fenced;
import std.cqrs.core;
import std.cqrs_pg.pg_store;
import std.cqrs_pg.outbox;

fn fence_ctx(epoch: Int): PgFenceCtx {
    PgFenceCtx { fence_key: "ledger-writer", epoch: epoch, idem_key: "append-1", deadline_ms: 2000 }
}

fn append_cmd(): PgAppendCmd {
    PgAppendCmd {
        stream_id: "acct-1",
        expected_ver: 0,
        ev_rec: PodEventRec { version: 1, event_type: 1, schema_ver: 1, fencing_epoch: 0, arg0: 0, arg1: 0, arg2: 0, arg3: 0 },
        payload: bytes_from_str("{}"),
        topic: "ledger",
        partition_key: "acct-1",
        producer_id: 1,
    }
}

pub fn main() with Foreign[Crypto], Net, Suspend, Clock {
    match pg_connect("127.0.0.1", 5432, "app", "ledger", classify(""), 2000) {
        Ok(conn) => {
            let fctx = fence_ctx(1);
            let cmd = append_cmd();
            match cqrs_pg_append_and_outbox(conn, fctx, cmd) {
                Ok(_) => { print("event and outbox row committed"); },
                Err(_) => { print("append refused"); },
            }
            match cqrs_outbox_fetch_unpublished(conn, 100, 2000) {
                Ok(_) => { print("unpublished rows fetched"); },
                Err(_) => { print("fetch refused"); },
            }
            match cqrs_outbox_mark_published(conn, 1, 2000) {
                Ok(_) => { print("rows marked published"); },
                Err(_) => { print("mark refused"); },
            }
            discard pg_close(conn);
        },
        Err(_) => { print("no database"); },
    }
}
```

`cqrs_pg_append_and_outbox(conn, fctx, cmd)` runs one statement that inserts the event and the outbox row and returns the outbox `seq`, inside `pg_fenced_tx`. `cqrs_pg_commit_full_tx(conn, fctx, cmd, proj_id, part_id, ckpt_offset)` adds the checkpoint in the same transaction. A `PgFenceCtx` with `deadline_ms <= 0` is refused with `PgError::Timeout` before anything is sent.

`pg_fenced_tx(c, fence_key, epoch, idem_key, sql, params, deadline_ms)` does, in one transaction:

1. `UPDATE caiman_fence SET epoch = $2 WHERE fence_key = $1 AND epoch <= $2`; zero rows affected rolls back and answers `Err(PgError::Fenced)`.
2. `SELECT result FROM caiman_idem WHERE idem_key = $1`; a row means the work was already done, so it commits and returns the stored result instead of running the statement again.
3. The caller's statement.
4. `INSERT INTO caiman_idem (idem_key, result) ... ON CONFLICT (idem_key) DO NOTHING`, then `COMMIT`.

The database password is a `Classified[Str]`, so it cannot reach a log by accident (runbook 003).

### 3. Hand the writer over

1. Stop the old writer's append loop and let its in-flight transactions finish. If it also serves HTTP/2, drain it first (runbook 001).
2. Start the new writer with an epoch higher than every epoch used so far. Its first fenced transaction raises the stored epoch.
3. If the old writer is still alive, its next transaction updates zero rows and answers `Err(PgError::Fenced)`. Treat that error as "stop writing", not as a retryable failure.
4. A checkpoint update refuses a stale proof: `cqrs_pg_update_ckpt` answers `Err(PgError::Fenced)` when `proof.epoch < fctx.epoch`.

### 4. Drain the outbox

`cqrs_outbox_relay_once(pg, broker_conn, kn_st, limit, deadline_ms)` fetches the unpublished rows, publishes each one and marks it published, and returns how many it relayed. The published batch carries the producer id and epoch of the row, so a broker that fences a superseded producer answers an error that `cqrs_outbox_publish_s1` maps to `PgError::Fenced`.

After a failover the backlog is whatever `published = FALSE` still holds; the relay resumes from there in `seq` order. A row is marked published only after its publish was acknowledged.

### 5. Read the stream and the proof

`cqrs_pg_load_events(conn, stream_id, after_version, max_rows, deadline_ms)` returns the events after a version in ascending order. `cqrs_pg_proof_offset`, `cqrs_pg_proof_epoch` and `cqrs_pg_proof_partition` read the `FencedCommitProof` a publish returns.

## Verify

- After the handover, the old writer's next append answers `Err(PgError::Fenced)` and writes nothing.
- `SELECT epoch FROM caiman_fence WHERE fence_key = 'ledger-writer'` shows the new epoch.
- `cqrs_outbox_fetch_unpublished` returns the backlog and `cqrs_outbox_relay_once` returns the relayed count; `SELECT count(*) FROM caiman_outbox WHERE published = FALSE` falls to zero.
- A retried append with the same `idem_key` returns the stored result and adds no second row to `caiman_events`.
- `pg_error_text_into(conn, audit, principal, object, reason, out)` writes the server's error text through the audited path, so an error message never carries a secret by accident.

## Rollback

- The epoch only moves forward: there is no way to lower it. To hand the writer back, start the other process with an epoch higher than the current one; the same procedure applies in the other direction.
- A missing fence row makes every transaction `Fenced`. Insert the row and retry; nothing was written.
- A relay that stops between publish and mark leaves the row unpublished, so the next pass republishes it. The producer id and epoch in the batch make the duplicate detectable by the broker.

## Not on this version

- No outbox failover helper: no leader election, no lease and no automatic relay restart. The relay is a loop the application runs.
- No dead-letter table for outbox rows: `caiman_outbox` has a `published` flag and nothing else.
- No schema migration tool: the two `migrations.sql` files are applied by your own runner.
- No connection pool in `std/cqrs_pg`: one `PgConn` per call site, closed with `pg_close`.
- `pg_fenced_tx` runs the caller's statement inside the fence transaction, so a slow statement holds the fence row for its duration.

## See also

- [std/postgres](../spec/STD_POSTGRES.md)
- [std/cqrs](../spec/STD_CQRS.md)
- [Language audit](../spec/LANG_AUDIT.md)
