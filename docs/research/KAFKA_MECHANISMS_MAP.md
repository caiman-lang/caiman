# Kafka mechanisms map: what a shipped broker needs, and what each stresses in Caiman

Status: current
Area: research
Covers: broker/broker.cm, Kafka 4.x mechanisms

Owner statement: a shipped broker needs Kafka's mechanisms (how it stores and processes, not only throughput). Not the priority now; kept in mind. This is a map, not a plan. No lane below is started.

## Sources and honesty label

- Read: `broker/NOT_IMPLEMENTED.md`; `bench/kafka_compare/REPORT.md` (worktree `../caiman-lane-014b`); RESEARCH_SURVEY T6, T24, F8; DECISIONS 13.9, 93.3, 72.1 (grep for partition, retention, replication, consumer group).
- Web: the Kafka docs pages (`kafka.apache.org/documentation`) returned only a redirect stub and the deep-link and GitHub raw fetches returned 404 in this session. So every description of Kafka's mechanisms below is **unverified, from background knowledge** (design doc sections "Persistence", "Efficiency", "Replication", "Log Compaction", "Quotas", and KIP-98, KIP-101, KIP-227 style references are named from memory). Before any lane starts, its plan must re-read the cited Kafka doc section or KIP.
- Our state (from NOT_IMPLEMENTED and REPORT): one topic `events`, one partition 0, one dense offset index (lane 012, 16 bytes per batch), sendfile or pread Fetch, policies `fsync` and `none`, no long poll (`max_wait_ms` ignored), no `batch-fsync`, no compression, no retention, no replication, no groups, no TLS/auth. Measured vs Kafka 4.3.1 only on Produce/Fetch hot paths, RF 1, no TLS.

## Table

Cost: S under a week of lane work, M one to three weeks, L more. Pri-L = priority for stressing the language usefully (1 highest). Pri-P = priority for a shippable product (1 highest). "Ours" is from NOT_IMPLEMENTED.

| # | Mechanism | What it is (unverified background) | Ours | Stresses in Caiman | Cost | Pri-L | Pri-P |
|---|---|---|---|---|---|---|---|
| 1 | Segmented log with roll | Partition log split into segment files (`.log`) named by base offset; roll on size or age; only active segment is written | partial (one segment, no roll) | File lifecycle and ownership: create, seal, close, delete across handles that connections hold (each connection has a read-only File on the segment today); fd limits; dir sync (F8 gap) | M | 2 | 2 |
| 2 | Offset index and time index (sparse) | `.index` maps offset to file position (one entry per `index.interval.bytes`, 4 KiB default); `.timeindex` maps timestamp to offset; binary search then scan | partial (offset index is dense since lane 012, earlier sparse; no time index; no ListOffsets by time) | mmap or pread of fixed-width records, binary search on proven bounds, rebuild at recovery; trade-off dense vs sparse is already measured | S | 5 | 3 |
| 3 | Retention by time/size | Background deletion of whole old segments past `retention.ms` or `retention.bytes` | no | Timers and a background task that deletes files while readers (sendfile in flight) still hold them: ownership/refcount of a segment; clock effect | S-M (needs #1) | 3 | 2 |
| 4 | Log compaction | Cleaner thread keeps the latest record per key; offset map; tombstones; cleaned head and dirty tail | no | Long-running background rewrite concurrent with appends and fetches; large hash map under an arena budget; crash-safe swap of files; flat memory soak | L | 4 | 5 (only for compacted topics, e.g. group offsets, which we can avoid) |
| 5 | Partitions and topics | Topic = N independent logs; key hash picks partition; Metadata lists them | no (events/0 only; error 3 otherwise) | Sharding across cores: one log owner per partition (DECISIONS 72.x plan H6), message passing between shards, cross-shard fairness, thread-per-core evidence T6 (Iggy: gain at 32 partitions, none at 8) | M | 1 | 1 |
| 6 | Leader/follower replication (ISR, high watermark, leader epoch) | Followers fetch from leader like consumers; ISR = in-sync followers; HW = min LEO over ISR, consumers see only up to HW; leader epoch (KIP-101) fixes truncation divergence | no (13.9 chose single node in v1) | State machines with failure injection; broker-to-broker client using our own Fetch; epoch checks on every request; the simulator (D-B) with partitions, delay, clock skew; truncation on a log we own | L | 1 | 3 (v1 promise is single-node fsync, DECISIONS 13.9) |
| 7 | Controller (KRaft) | Raft quorum of metadata log (topics, partitions, leaders, ISR changes); brokers apply the log | no | Consensus (leader election, log matching, snapshots), timers, deterministic simulation. Survey F8 says Raft-replicated metadata beats gossip | L | 1 | 4 (needed only with #6) |
| 8 | Consumer groups (coordinator, rebalance, committed offsets) | A broker is coordinator per group; JoinGroup/SyncGroup/Heartbeat state machine; assignment by leader client; offsets stored in internal compacted topic `__consumer_offsets`; KIP-848 moves assignment to the broker (new protocol, GA in 4.0, unverified) | no | Session timeouts (timers), a per-group state machine with generations, many parked requests, internal topic written by the broker itself (needs #5, #4 or a simpler offsets store) | M-L | 2 | 1 (real clients expect it) |
| 9 | Long-poll Fetch and purgatory | Fetch waits up to `max_wait_ms` for `min_bytes`; delayed operations kept in a timing wheel and completed by events (also delayed Produce for acks=all) | no (answers at once; wait ignored) | Timers, parked-request registry, wake on append, cancellation when a connection closes; the scheduler waits on both socket and timer. Same machinery as batch-fsync syncer | S-M | 1 | 1 |
| 10 | Quotas | Per-client-id or user byte-rate and request-time quotas; the broker delays the response (throttle time) instead of rejecting | no | Token bucket per key with a clock; delayed responses reuse purgatory timers; budget as credit (survey F8) | S | 6 | 4 |
| 11 | Compression | Batch-level gzip, snappy, lz4, zstd; the broker stores batches as received and does not recompress; consumer decompresses | no (batch rejected, error 87) | Foreign-code or codec in the C runtime, buffer sizing, CRC over compressed bytes; zero-copy still holds because broker stores the batch as is | M (decode only if validation of record count needed; otherwise S) | 6 | 2 (clients default to producers with compression enabled in many setups, unverified) |
| 12 | Idempotent producer and transactions | Producer id and epoch plus per-partition sequence number for dedupe (KIP-98); transactions add a coordinator, transaction log, control batches, `read_committed` with last stable offset | no | Idempotence: per-producer state in the partition owner, recovered from the log (snapshots). Transactions: a second state machine plus two-phase marker writes across partitions: the hardest cross-shard case | M (idempotence), L (transactions) | 3 | 3 idempotence, 6 transactions |
| 13 | Page-cache I/O and sendfile | Kafka does no user-space cache; writes go to the OS page cache; fetch uses sendfile for plaintext, so data skips user space | yes (sendfile default, `CAIMAN_SENDFILE=1`; pread fallback) | Already exercised. Open items: TLS breaks sendfile (kTLS or copy), cold-read and tail-read not benchmarked (REPORT scope limits) | S | 7 | done |
| 14 | Flush policy | Kafka default leaves flushing to the OS and relies on replication for durability; `flush.messages`/`flush.ms` optional | partial (`fsync`, `none`; no `batch-fsync`; no dir sync; power loss untested) | Group-commit syncer: a background task woken by timer or request; acks counted after sync; power-loss test needs failure injection (a fault-injecting file layer) | S-M | 2 | 2 |
| 15 | ACL / auth (SASL, TLS) | TLS for transport; SASL (PLAIN, SCRAM, OAUTHBEARER) for identity; authorizer checks per request | no | TLS in a no-GC runtime: foreign library, handshake state machine, buffers that outlive a request, sendfile loss; secrets handling; per-request authorization lookup | L (TLS), M (SASL/ACL) | 5 | 2 (cannot ship on a network without it) |

## Short analysis

1. The measured win (REPORT: 1.4 to 2.4x MB/s, 0.17 to 0.25x CPU per GB, RF 1, no TLS) covers only rows 13 and part of 14. Redpanda's and Kafka's costs sit elsewhere: replication, TLS and keys (survey T6: Vanlightly saw Redpanda fall short at TLS and many producers). Claims beyond the hot path need rows 5, 6, 15.
2. The cheapest language-stress with real product value is the timer family: long poll (9), `batch-fsync` (14), quotas (10) and retention (3) all need "a task that waits on a clock or an event and a registry of parked work". One lane builds the primitive and four features reuse it.
3. Partitions (5) are the gate for most others: groups, replication, transactions, compaction and the core-scaling claim need more than one log. It is also the largest test of "one owner per shard" in the type system.
4. Replication, KRaft and transactions are the real consensus and failure-injection stress, but they are L cost and the v1 promise (13.9) is a single node with a declared fsync policy. Keep them for the scale-up phase (93.3) and the simulator work.
5. For a shippable product the order differs: groups (8), long poll (9), partitions (5), TLS/SASL (15) come first because stock clients (Java, librdkafka) depend on them. Compaction (4) can be avoided by storing group offsets another way; this is a design choice to check against Kafka clients, unverified.
6. Do not claim Kafka compatibility beyond the APIs the loadgen uses (Produce v3, Fetch v4, Metadata v1, ApiVersions v0) until real client libraries run (93.3 lists this as a step).

## Recommended order of lanes (none started; goals only)

1. **Parked-work primitive plus long-poll Fetch.** Timer/event wait registry in the runtime; Fetch honors `max_wait_ms` and `min_bytes`; cancel on close. Reuse for `batch-fsync` (row 14) as its second user.
2. **Segment lifecycle: roll, retention, time index.** Sealed segments, size/age roll, delete with in-flight readers, ListOffsets by time, recovery across segments.
3. **Multi-topic, multi-partition with one log owner per shard.** Metadata for N partitions, key partitioning in the test client, H6 core-scaling benchmark per DECISIONS 72.x.
4. **Consumer groups v1.** Coordinator state machine, session timers, committed offsets in a simple broker-owned store (no compaction), tested with a real client library.
5. **Failure injection and durability proof.** Fault-injecting file layer and kill/power-loss tests on rows 1, 14; also idempotent producer (sequence dedupe recovered from the log) since it needs the same recovery tests.
6. **TLS and SASL/PLAIN.** Foreign TLS library under the ownership rules, sendfile fallback measured against the 014 baseline. Replication/KRaft/transactions remain after this, as a scale-up-phase design item (not in this list).

Check before starting any lane: DECISIONS.md is authoritative; this map does not override 13.9 or 93.3.
