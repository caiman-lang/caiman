# broker/s1: Replicated Shared-WAL Kafka-Subset Broker

Status: current
Area: broker
Covers: broker/s1/caiman.toml, broker/s1/wal.cm, broker/s1/index.cm, broker/s1/recovery.cm, broker/s1/commit.cm, broker/s1/fencing.cm, broker/s1/snapshots.cm, broker/s1/repl.cm, broker/s1/election.cm, broker/s1/sim.cm, broker/s1/main.cm, prototype/tests/broker_s1.rs

`broker/s1/` (`B-2401`, `B-2407`, `B-2414`, `B-2415`, `B-2422`, `B-2427`) is a layer-3 Caiman package (`package = "broker_s1"`, `depends = ["std", "lease"]`, `shared = ["std", "lease"]`, `exposes = ["*"]`) implementing S1's replicated, idempotent, compacted-snapshot Kafka-subset broker over a shared WAL (`wal-<20 digits>.log`). Every wire integer is big-endian, and `broker/s1/*.cm` uses zero `sleep`, timer, or `test_clock_advance` calls.

## 1. Shared WAL, Sparse Indexes & Windowed Recovery (`B-2401`)

- **WAL (`wal.cm`)**: Segments `wal-<20 digits>.log` roll at `64 MiB` (`67,108,864` bytes; configurable via CLI for tests) and enforce `dir_sync(data_dir)` before acknowledging any record in a new segment. Each record is framed as `u32 len | u32 crc32c | u32 partition_id | u32 leader_epoch | u64 group_seq | u64 base_offset | Kafka v2 batch` (stamping `baseOffset` and `partitionLeaderEpoch` in place). `partitions.meta` is CRC32C-framed and atomically replaced with `file_replace`.
- **Sparse Index (`index.cm`)**: Per-partition `64 KiB`-stride sparse index plus a dense tail of recent batches (`>= 1,024`) and a 16-entry `(epoch, start_offset)` leader-epoch cache in a single flat `Bytes` slab supporting `1` to `500+` partitions.
- **Recovery (`recovery.cm`)**: `checkpoint.meta` uses `CMSNAP01` (`std/streamstore` + `file_replace`) to persist HW offsets, epoch caches, fencing state, compacted snapshot index, and replication state. If `clean.marker` and a valid `checkpoint.meta` exist at startup, WAL scanning is skipped (`P-B4 < 10 ms`) and `clean.marker` is unlinked. Crash recovery scans forward from `checkpoint.meta` in a `2 MiB` (`2,097,152` byte) window (`P-B5 < 250 ms`), rebuilds all tables, and truncates torn tails via `file_truncate` + `file_sync` + `dir_sync`.

## 2. Zero-Timer Smart-Batching Group Commit (`B-2407`)

- **Owner Loop (`commit.cm`)**: A single owner riverflow drains `Channel[Req]` (`recv` when idle, `try_recv` up to `1,024` requests or `512 KiB` when active) into one contiguous `Bytes` group buffer, issues one `file_append`, pushes `REPL Append` frames to followers before `file_sync`, and gates replies strictly on durable quorum (`acks=0` is refused on all topics; `acks=1` and `acks=-1` follow the same durable quorum rule; failure returns Kafka error `7` `REQUEST_TIMED_OUT`).

## 3. Idempotent Produce & Writer Fencing (`B-2414`)

- **`fencing.cm`**: Parses signed Kafka v2 `producer_id` (`+43`), `producer_epoch` (`+51`), `base_sequence` (`+53`), and `last_offset_delta` (`+23`). `producer_id == -1` keeps S0 non-idempotent semantics. For `producer_id >= 0`, `fence_family = producer_id >> 20` tracks `(max_pid, max_pepoch)`, `expected_next_seq`, and a 5-entry deduplication ring per `(fence_family, partition_id)`: stale writer/epoch returns error `47` (`INVALID_PRODUCER_EPOCH`), sequence gaps return error `45` (`OUT_OF_ORDER_SEQUENCE_NUMBER`), and duplicate retries return the original `base_offset` without re-appending. State persists across `checkpoint.meta` and WAL crash replay.

## 4. `CMSNAP01` Compacted Snapshots & Copy-Forward Cleaner (`B-2415`)

- **`snapshots.cm`**: Topics prefixed `"snap."` decode inner Kafka v2 records, reject null/empty keys or invalid `CMSNAP01` frames (`ss_snap_decode`) with Kafka error `87` (`INVALID_RECORD`), and index latest `(seg_seq, wal_pos, offset)` per `(partition_id || key)` in `hk_new` (`snap_fetch_latest` O(1) lookup, `P-B2 < 30 ms` p99).
- **Copy-Forward Cleaner (`CMCLEAN1`)**: Scans closed WAL segments, copies live `snap.<event>` records through `commit.cm`'s durable commit/sync path (`producerId = -1`), updates the key index, and unlinks superseded segments + `dir_sync` only after durable copy-forward.

## 5. 2-of-3 Replication (`B-2422`) & Lease Election (`B-2427`)

- **Replication (`repl.cm`)**: `32` replication groups (`partition_id % 32`) communicate over CSPK v1 frames (`u32 len | u32 crc32c | u16 kind | u16 ver=1`, max `16 MiB`): `32` (`Append`), `33` (`Ack`), and `34` (`Truncate`). Followers validate `leader_epoch >= promised_epoch`, invoke KIP-101 `Truncate` + `rec_truncate_group` on divergence/gap, and call `file_sync` before sending `Ack`. Leader `hw_group_seq` is the 2nd highest of `durable_seq[0..3]`; `Fetch v4` never exposes offsets above `HW`.
- **Lease Leadership (`election.cm`)**: Uses `std/lease` on key `"group/<g>"` across 3 embedded durable voters (`TTL = 2000 ms`, `renew = 500 ms`, `rho = 0.01`, `delta = 100 ms`) with up-to-date hints `(log_epoch, log_end)`. Leaders self-fence via `lease_valid(grant)` before `Produce`/`Fetch` (error `6` `NOT_LEADER_OR_FOLLOWER`), and `Metadata v1` returns all 3 brokers, real leaders, `replicas = [0, 1, 2]`, and `isr` (`ack_lag < 500 ms`).
- **200-Seed Simulator (`sim.cm`)**: Exports `broker_sim_run(seeds: Int): Bool` verifying zero lost acked writes, strictly monotone non-repeating offsets, and zero zombie commits across 200 seeded runs with partitions, packet loss, delays, crashes, and clock skew `<= rho`.
