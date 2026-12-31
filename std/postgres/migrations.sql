-- B-2421: Fencing epoch and idempotency tables for std/postgres fenced transactions.
CREATE TABLE IF NOT EXISTS caiman_fence (
    fence_key TEXT PRIMARY KEY,
    epoch BIGINT NOT NULL
);

CREATE TABLE IF NOT EXISTS caiman_idem (
    idem_key TEXT PRIMARY KEY,
    result BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
