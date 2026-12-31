-- B-2453: Event store, transactional outbox, and monotonic projection checkpoint tables for std/cqrs_pg.
-- Requires std/postgres/migrations.sql (caiman_fence, caiman_idem) from B-2421.

CREATE TABLE IF NOT EXISTS caiman_events (
    stream_id TEXT NOT NULL,
    version BIGINT NOT NULL,
    event_type INT NOT NULL,
    schema_ver INT NOT NULL,
    payload BYTEA NOT NULL,
    fencing_epoch BIGINT NOT NULL,
    PRIMARY KEY (stream_id, version)
);

CREATE TABLE IF NOT EXISTS caiman_outbox (
    seq BIGSERIAL PRIMARY KEY,
    topic TEXT NOT NULL,
    partition_key TEXT NOT NULL,
    event_type INT NOT NULL,
    schema_ver INT NOT NULL,
    payload BYTEA NOT NULL,
    producer_id BIGINT NOT NULL,
    producer_epoch INT NOT NULL,
    published BOOLEAN NOT NULL DEFAULT FALSE
);

CREATE TABLE IF NOT EXISTS caiman_proj_ckpt (
    projector_id TEXT NOT NULL,
    partition_id INT NOT NULL,
    last_offset BIGINT NOT NULL,
    fencing_epoch BIGINT NOT NULL,
    PRIMARY KEY (projector_id, partition_id)
);
