# caiman-broker Stage S1: multi-partition replicated log, quorum 2-of-3 with fencing epochs, group commit and CMSNAP01 snapshots

Status: draft
Area: broker
Covers: broker/broker_std.cm, broker/broker.cm, broker/NOT_IMPLEMENTED.md, broker/FINDINGS.md, std/streamstore.cm, std/kafka.cm, std/kafkanet.cm

**Date:** 2026-12-28. **Supersedes:** none. It fills the replication S1 design that docs/plans/V1_GOAL_COVERAGE.md:170 plans and that was never written. **Base:** `047fcdbde` (origin/main). **Companions:** `docs/design/DISTRIBUTED_ACTOR_MESH_AND_REACTOR_SCALE_SPEC.md` (std/lease, the mesh, the runtime pieces) and `docs/design/DISTRIBUTED_ACTOR_MESH_AND_REACTOR_SCALE_SPEC.md` (the workload, the topology, the cost model, and the open decisions O1 to O17). **Items:** B-2401, B-2407, B-2414, B-2415, B-2422, B-2427, B-2430 (section 11).

This is a design. Nothing under `broker/s1/` exists. Facts name a `file:line` on the base commit. Numbers are budgets or predictions. Claims follow DECISIONS 62.3 and 73.1:

- The allowed statement stays "competitive with a naive Rust broker, using less memory" where the intervals support it.
- Nothing here compares S1 with Kafka, Redpanda or any other replicated product, because no such measurement exists.

## Glossary for the owner

- **Partition:** one ordered log. An actor-mesh service uses one partition per shard slot, so events of one slot are totally ordered and independent of other slots.
- **WAL (write-ahead log):** the file every write is appended to before it is acknowledged.
- **fdatasync:** asks the disk to make the written data durable. It is the slow step, about 0.05 to 2 ms depending on the disk.
- **Group commit:** many writes waiting at the same moment are appended together and made durable with **one** fdatasync, then all of them are acknowledged.
- **Replica:** a copy of a partition on another broker. S1 keeps 3 copies, one per broker.
- **Leader:** the replica that accepts writes for a partition. The others are followers.
- **High watermark (HW):** the offset up to which a record is on at least 2 of the 3 brokers, on disk. Only records below it are acknowledged and readable.
- **Leader epoch:** a number that grows by one every time a partition group changes leader. A record is stamped with the epoch of the leader that wrote it.
- **Producer epoch (fencing):** a number the writer (here, the section actor) puts in every batch. The broker refuses batches from an older epoch.
- **Snapshot (CMSNAP01):** the whole state of one actor at one log offset, in the existing CRC-framed format of std/streamstore. With it, replay reads the snapshot plus a short tail instead of the whole history.
- **Compaction:** deleting old records of a key once a newer snapshot of that key exists.
- **StatefulSet:** a Kubernetes workload with stable names (`caiman-broker-0`, `-1`, `-2`) and its own disk per pod.

## 1. What S0 is today (`file:line`)

| # | Fact | Where |
|---|---|---|
| B1 | Kafka subset: ApiVersions v0, Metadata v1, Produce v3 (magic 2), Fetch v4. Dispatch is `api*65536+ver`. Any other key closes the connection. | broker/broker.cm:1-2, :812-834; broker/broker_std.cm:792-830 |
| B2 | One topic, `events`, partition 0 only. Metadata hard-codes leader 0, replicas [0], isr [0]. | broker/broker_std.cm:104-110, :558-605; broker/NOT_IMPLEMENTED.md:18-19 |
| B3 | One segment file. Client batches are stored unchanged except baseOffset, which is rewritten in place. The index is in memory: 16 B per batch plus a 24 B header. | broker/broker_std.cm:207-250, :293-328 |
| B4 | The batch CRC-32C covers from attributes (p+21) to the end, so baseOffset (p+0) and partitionLeaderEpoch (p+12) can be stamped without recomputing it. S0 never writes p+12 (inferred from the code). | broker/broker_std.cm:139-166 |
| B5 | Recovery reads the **whole** segment into one `Bytes`, keeps the valid prefix, truncates the torn tail and fsyncs. | broker/broker_std.cm:888-920 (`bytes_new(size)` at :896) |
| B6 | Durability is `file_sync` after each append, before the ack (policy `fsync`, the default) or no sync (`none`). `batch-fsync` is refused with exit 2. The directory is never fsynced. On Linux `file_sync` is `fdatasync`. On macOS it is `F_BARRIERFSYNC`, and `F_FULLFSYNC` is used for directories. | broker/broker_std.cm:293-328 (`file_sync` at :311); broker/NOT_IMPLEMENTED.md:12-15, :47-48; runtime/os/linux/io.h:50; runtime/os/macos/io.h:39-68 |
| B7 | One riverflow per connection, plus one owner riverflow that holds the file, the index and `next`, reached over `channel(64, Block)`. Each session has a reply `channel(1)`. Fetch uses `sendfile`. | broker/broker_std.cm:483-540, :872-886, :938-955 |
| B8 | The listener is `tcp_listen(port)`: 127.0.0.1, backlog 128. | broker/broker_std.cm:947; runtime/os/linux/io.h:179-215 |
| B9 | Measured on host W: Produce 22.0k req/s against 21.7k for naive Rust and 49.1k for the tuned Rust twin. 45.6 us CPU per request. Peak RSS 21.5 MB against 13.9 MB (H3). No startup-time number exists. | DECISIONS 75.1 (DECISIONS.md:962) |
| B10 | Per Produce: 5.0 syscalls, 31 allocations, 33.4 KB copied. Live blocks stay flat. | broker/NOT_IMPLEMENTED.md:33-43 |
| B11 | Not implemented: replication, transactions, idempotence, retention, several topics or partitions, compression, long poll. | broker/NOT_IMPLEMENTED.md:12-24 |
| B12 | `CMSNAP01` exists as the snapshot frame of std/streamstore: `u32 size | u32 crc32c | 10 u64 slots | state`, two ping-pong slots and `file_replace`. Power loss is untested. | std/streamstore.cm:166-200; docs/spec/STD_STREAMSTORE.md:28-31; DECISIONS 117.347 |
| B13 | `std/kafka` writes `acks` as given and sets partition leader epoch and producer epoch to -1. | std/kafka.cm:241-245, :305-306 |
| B14 | `fencing_epoch` gets 0 hits anywhere. No lease or epoch code exists in std. | grep; docs/design/CSPARK_PROTOCOL_AND_ENGINE_SPEC.md:34 |

**Contradiction C3 (recorded, not resolved here).** DECISIONS 13.9 (DECISIONS.md:390) says "the segment format keeps leader epochs, the high watermark and producer state ... so replication (Raft as a library, D-G) is added without a format change". The S0 code persists none of these (B3, B4). S1 adds them (section 3.3) without changing the record batch bytes. O11 proposes the wording that would amend 13.9.

**Scope against DATA_INFRA_VISION S1.** The vision's S1 is "Replicated broker (Raft), transactions" (docs/design/DATA_INFRA_VISION.md:87). This document delivers the replicated-log part only. Transactions stay out. Call it **S1a**. Its exit criteria are the vision's, minus transactions:

- simulator partition tests under a fixed seed set;
- Jepsen-style checks against the real binary;
- a stated Kafka client range. For S1a that is the four APIs of B1 plus idempotent Produce fields; stock clients with `enable.idempotence=false` are unchanged.

## 2. Where the code goes (O7)

S1a is a new package, `broker/s1/` (layer 2, like broker/caiman.toml:3), started from a copy of `broker/broker_std.cm`. `broker/broker.cm` and `broker/broker_std.cm` stay as they are. They are the S0 references whose hash every benchmark result names (DECISIONS 73.1). Editing them in place would break the provenance of every earlier result.

Modules:

| Module | Owns |
|---|---|
| `log.cm` | The shared WAL and the partition indexes |
| `commit.cm` | Group commit |
| `producer_state.cm` | Idempotence and fencing |
| `snapshot.cm` and `compact.cm` | Snapshots and compaction |
| `replica.cm` | Replication |
| `election.cm` | Leadership |
| `main.cm` | Wire dispatch |

## 3. Log layout (B-2401)

### 3.1 One shared WAL per broker, many partitions

The workload is many small, independent partitions: 200 to 500 sections per event, records of about 64 to 512 bytes.

One file per partition would mean one fdatasync per partition touched by a commit group, so up to hundreds per group. S1a therefore keeps **one WAL per broker** (O17), the arrangement of a Raft log or a database redo log:

- WAL segments are named `wal-<first_group_seq, 20 digits>.log` and roll at 64 MiB.
- A WAL record is `u32 length | u32 crc32c(rest) | u32 partition_id | u32 leader_epoch | u64 group_seq | u64 base_offset | Kafka v2 record batch`. The batch keeps its own CRC (B4). baseOffset and partitionLeaderEpoch are stamped by the leader. The header is 32 bytes.
- Each partition has an in-memory **sparse index**: one entry `(base_offset, wal_segment, wal_pos)` per 64 KiB of the partition's data, plus the dense tail of the last 1,024 batches. A Fetch seeks with the sparse index, then scans forward at most 64 KiB.
- `partition_id` maps to `(topic, partition)` through a small metadata file, `partitions.meta`, which is CRC-framed and replaced with `file_replace`.

### 3.2 Windowed recovery

Recovery does not read whole files (that is B5's cost):

- It starts from the last checkpoint (section 3.3).
- It scans forward in a 2 MiB window (the design of docs/measurements/RECOVERY_SCAN_SPIKE.md:16-28, peak 2,097,648 bytes for 1 GiB).
- It rebuilds the sparse indexes, truncates the torn tail and fsyncs the WAL **and its directory**. A new segment's directory entry is made durable with `dir_sync` before the first record in it is acknowledged, which closes F8 (broker/NOT_IMPLEMENTED.md:47-48).

### 3.3 Partition metadata: the 13.9 promise kept

Every 5 s, and at clean shutdown, `checkpoint.meta` is written (a CMSNAP01 frame, through `file_replace`). For each partition it holds:

1. the **leader-epoch cache**: `(epoch, start_offset)` pairs, the last 16;
2. the **HW checkpoint**;
3. the **producer state** (section 4);
4. the WAL position up to which the checkpoint is complete.

A clean shutdown also writes `clean.marker`. Startup with the marker skips the scan entirely.

### 3.4 Example actor-mesh topic layout

| Topic | Partitions | Key | Retention |
|---|---|---|---|
| `events.<domain>` | one per `SectionId` | none (actor events) | until covered by a snapshot, then 24 h |
| `queue.<event>` | one per queue shard | none | 24 h |
| `snap.<event>` | same count as events | actor key | compacted: the latest per key |
| `ledger.<event>` | 1 | none | 30 days; CAIMAUD1 entries mirrored for audit (std/audit.cm:89) |

## 4. Idempotent produce and writer fencing (B-2414)

S1a implements the Kafka idempotent-producer fields of the v2 batch header (O8). The batch carries `producerId` (int64), `producerEpoch` (int16) and `baseSequence` (int32). All three are covered by the CRC, so the broker can trust them.

**Writer mapping** for a mesh actor (the companion mesh document, section 10.4):

- `producerId = slot_id * 2^20 + (lease_epoch >> 15)`
- `producerEpoch = lease_epoch & 0x7FFF`

The **fence family** is `producerId >> 20` (the slot). For each `(family, partition)` the broker keeps the highest `(producerId, producerEpoch)` it has seen and the last 5 `(baseSequence, lastOffsetDelta, offset)` entries.

**Rules,** applied by the partition leader before append:

1. If `(producerId, producerEpoch)` is lower than the family's stored pair, refuse with error 47 `INVALID_PRODUCER_EPOCH`. That is the zombie fence.
2. If it is higher, the new writer wins: store the pair and reset its sequences.
3. If the pair is equal and `baseSequence` matches one of the last 5, it is a retry. Answer with the **original** offset and append nothing. That is idempotence.
4. If the pair is equal and `baseSequence` is not the next expected value, refuse with error 45 `OUT_OF_ORDER_SEQUENCE_NUMBER`.
5. `producerId == -1` means not idempotent. Stock clients keep S0 behaviour.

**Memory.** 500 partitions x 16 families x 96 B is about 750 KiB. This state is part of `checkpoint.meta` and is replicated with the log, because followers apply the same rules when they append.

## 5. Replication: quorum 2-of-3 (B-2422)

### 5.1 Partition groups

The partitions of a broker set are hashed into **32 replication groups**. Each group has one leader broker and two followers, and all three brokers hold every group.

Leadership is per group, not per partition. With 32 groups, leases cost 32 renewals every 500 ms, and leaders spread evenly across the 3 brokers (about 11 groups each).

### 5.2 Push stream with durable acks

- The leader appends a commit group to its WAL (section 6). At the same time it pushes the group's records for each replication group to both followers. This is one persistent connection per follower pair, with frames `REPL` = CSPK header (docs/design/CSPARK_PROTOCOL_AND_ENGINE_SPEC.md:110-113) with kind 32 (`Append`), 33 (`Ack`) and 34 (`Truncate`).
- A follower appends to its own WAL using group commit and answers `Ack { group, group_seq_durable }` **after** its fdatasync.
- The leader advances a group's HW to the highest `group_seq` that is durable on **2 of 3** brokers, counting itself only after its own fdatasync. Every Produce (`acks=all`, `-1` or `1`) is answered only once the HW covers its batch (section 6, guard 4). `acks=0` is refused.
- Followers serve no client reads. Fetch goes to the leader and returns only records below the HW.

**Commit latency** is the larger of (leader fdatasync) and (push one way + follower fdatasync + ack one way). The leader does not wait for its own sync before it pushes.

### 5.3 Leader change and truncation

A new leader of group `g` takes leader epoch `e+1` (section 5.4). Each follower then sends `Truncate?{ last_epoch, end_seq }`. The leader answers with the end of that epoch in its own epoch cache. The follower truncates anything beyond it. This is the leader-epoch method of Kafka KIP-101.

Records above the old HW that the new leader lacks were never acknowledged, so dropping them loses no acknowledged write.

### 5.4 Election (B-2427)

Group leadership is a `std/lease` lease on key `group/<g>`. The voters are the 3 brokers themselves (O4).

- A candidate's `Prepare` carries the **up-to-date hint** `(last_leader_epoch, group_seq_end)` of its log for that group. A voter that holds a replica refuses to promise if its own pair is greater (mesh document, section 9).
- **Safety argument (sketch).** A record is acknowledged only when durable on 2 of 3 brokers. A lease grant needs promises from 2 of 3 voters. Any two majorities of 3 share a broker. That broker holds the record and refuses a candidate whose log is shorter in `(epoch, seq)` order. So every new leader holds every acknowledged record. This is Raft's election restriction (DATA_INFRA_VISION D-G, :74-75: "Raft or another consensus protocol is a library"). O3 decides whether a full Raft library replaces it.
- The lease TTL is 2,000 ms, renewal every 500 ms (O5). A leader whose lease lapses stops answering Produce **before** its validity deadline, which is self-fencing. Its followers also stop acking an old epoch once they promised a newer one. A zombie leader cannot reach 2 durable acks, so it cannot acknowledge anything.
- **Metadata v1** answers the real `leader`, `replicas = [0,1,2]` and `isr` (followers whose `Ack` lag is under 500 ms) per partition. Clients learn the leader by retrying on error 6 `NOT_LEADER_FOR_PARTITION`.

### 5.5 Simulation and Jepsen-style checks

- `broker/s1/sim.cm` runs 3 brokers, the lease voters and seeded clients in one process. It injects message loss, delay, 2-vs-1 and 1-1-1 partitions, crash-restart with torn tails, and clock skew of up to rho.
- After each run, a checker verifies:
  - **linearizable acknowledged appends per partition:** every acknowledged offset is readable at the same position after any later election, and offsets never repeat or go backwards;
  - **no acknowledged record lost;**
  - **zombie writes refused** (rule 1).
- B-2430 repeats the 2-vs-1 case on the real binary with 3 containers and `docker network disconnect` on Colima (CSPARK's method, docs/design/CSPARK_PROTOCOL_AND_ENGINE_SPEC.md:226).

```mermaid
sequenceDiagram
    participant P as Producer (section actor, epoch e)
    participant L as Leader broker (group g, epoch le)
    participant F1 as Follower 1
    participant F2 as Follower 2
    P->>L: Produce acks=all (pid, pe, seq)
    L->>L: fence + idempotence check
    par leader durable
        L->>L: append to WAL, group fdatasync
    and replicate
        L->>F1: REPL Append(g, seq)
        L->>F2: REPL Append(g, seq)
        F1->>F1: append, group fdatasync
        F1-->>L: Ack(g, seq durable)
    end
    L->>L: HW = 2nd highest durable seq
    L-->>P: Produce ok (offset)
```

## 6. Group commit with smart batching (B-2407)

**No-regression guard 4.** Group commit must never add latency at low load and must never acknowledge early:

- No fixed sleep, linger or timer may be used to gather a batch.
- When no flush is in flight, the first request is written, replicated and synced **at once**.
- Requests are gathered **only while a flush is in flight**.
- No producer is ever answered before durable quorum.

**Mechanism.** One **commit riverflow** per broker owns the WAL file. It replaces S0's owner riverflow (B7) for writes. Each produce session sends its validated batch over `channel(1024, Block)` and waits on its reply channel. The commit riverflow is a two-state loop:

1. **Idle (no flush in flight).** Block on the channel for one request. As soon as it arrives, take **only what is already queued** (normally just that one request), and go to step 3. There is no waiting for more: at N=1 the added latency is 0 ms.
2. **Flush in flight.** While the previous group's fdatasync and its replication acks are outstanding, newly arriving requests simply wait in the channel. They are not touched.
3. **Form and start a group.** Drain everything queued at this moment (`try_recv` when B-203 lands; until then a counted drain of `ch_len` items), up to 512 KiB or 1,024 requests. Then:
   - apply fencing and idempotence per batch (section 4);
   - stamp offsets and epochs;
   - issue one write: `io_file_write_parts` (std/io; internally one `writev`) of all WAL records once B-2426 lands, or one contiguous group buffer before that (one memcpy per batch; S0 already copies 33.4 KB per Produce, B10);
   - push the group to both followers (section 5.2);
   - start the leader's `file_sync` (fdatasync on Linux).

   The group is now in flight.
4. **Complete.** When the leader's sync has returned **and** one follower's durable `Ack` covers the group, the HW advances (2 of 3 durable). Every request in the group is answered, in offset order. If the queue is non-empty, go to step 3 at once (the requests that waited form the next group). Otherwise go to step 1.

Groups are therefore sized by the disk and the network themselves: the slower the sync, the more requests wait, the bigger the next group. One group is in flight at a time per broker, so the WAL order equals the acknowledgement order.

**Acknowledgement rule** (blocking). A Produce is answered `OK` only when its batch is below the HW, which means durable (fdatasync returned) on at least 2 of 3 brokers:

- `acks=all`/`-1` and `acks=1` are both held to that rule in S1a. `acks=1` gives no weaker promise here; it is documented as equal to `all`.
- `acks=0` is refused for every topic, with error 87-style text in the logs, because a fire-and-forget write cannot be fenced or acknowledged.
- A group whose sync fails, or that cannot reach quorum before the producer's `timeout_ms`, answers every request with error 7 `REQUEST_TIMED_OUT`, or with error 6 on a lost lease. Nothing in it is ever acknowledged.

**Durability is not weakened.** This is DECISIONS 13.9's `fsync` policy with batching: every acknowledged write was synced on 2 brokers. There is no time window to state, because no timer gathers anything.

**Cost model** (prediction P-B1, arithmetic plus judgement). Let `s` be the fdatasync time:

- local NVMe instance storage, judgement: 50 to 200 us;
- network block storage of the gp3 class, judgement: 0.5 to 2 ms.

At an arrival rate `r` per broker, a group holds about `max(1, r x (s + t_repl))` requests. At 20,000 holds per second over 3 leader brokers (about 6,700 each) and `s + t_repl` of about 1 ms, groups hold about 7 requests. That is about **1,000 fdatasync calls per second per broker**, against 6,700 without group commit. Write IOPS are bounded by the sync rate, not the request rate. A disk with 3,000 baseline IOPS is enough, so no high-IOPS volume is needed (actor-mesh specification).

**Tests (blocking).**

- (a) **N=1 latency.** One producer, one request at a time: p50 and p99 Produce latency equal the one-sync-per-request baseline within its noise band (no added wait).
- (b) **Burst.** 1,024 concurrent producers: the number of fdatasync calls is at most the number of groups, with groups of more than 1 request observed.
- (c) **No early ack.** A fault-injection hook fails the follower's sync, then the leader's. No request is answered `OK`, and every answered offset is readable after recovery.
- (d) **Timer audit.** A grep check that `commit.cm` calls no sleep or timer builtin.

**Reversal trigger R-B1.** If (a) shows any added p99 latency at N=1 beyond noise, the group formation path is wrong (the design adds none). Fix it before any merge. Do not add a threshold.

## 7. Snapshots and compaction (B-2415)

### 7.1 Format

A snapshot is a record in `snap.<event>`, keyed by the actor key, whose value is one CMSNAP01 frame (std/streamstore.cm:166-200, encoded with `ss_snap_encode`). The 10 slots are:

| Slot | Meaning |
|---|---|
| partition | the section partition id |
| gen | the lease epoch that wrote it |
| resume | the `tickets` offset of the last applied event |
| input_chk | CRC-32C of the partition state |
| cfg_digest | digest of the weights table |
| rule_digest | digest of the pricing rule |
| nrec | the count of seats |
| slots 8 to 10 | reserved, 0 |

The state is the section's row bitboards, holds, payment-in-flight entries and the idempotency table (actor-mesh specification).

### 7.2 Writing and replay

- An actor writes a snapshot every 1,000 events or 5 s, whichever comes first, and always on drain.
- Replay, done by the mesh failover of B-2431:
  1. fetch the latest snapshot of the key, read from the compacted index (section 7.3);
  2. fetch `tickets.<event>/<p>` from `resume + 1` to the HW;
  3. apply.

**Prediction P-B2** (judgement, credence 60%). For a 2,000-seat section, the snapshot is at most 200 KiB (dominated by the 4,096-entry idempotency table of 48 B per entry), the tail at most 1,000 events of 64 B, and transfer plus decode plus apply takes 3 to 10 ms on a same-zone network. The budget is **under 30 ms at p99**.

### 7.3 Compaction

`snap.<event>` keeps, in memory, the WAL position of the latest snapshot per key (a SwissTable `hk_upsert_slice` from B-2392; 500 keys at 32 B).

A WAL segment is deleted when, for every partition with records in it:

- the records are below the retention point;
- the latest snapshot record of every key in it has been **copied forward**, that is, re-appended to the WAL tail as part of a normal commit group.

This is log-structured cleaning. It never rewrites a segment in place.

## 8. Footprint and startup budgets (B-2430)

| Id | What | Budget | Prediction (kind) |
|---|---|---|---|
| P-B3 | RSS, 500 partitions, 70 client connections, 2 replication links, steady state | at most 128 MiB | 25 to 45 MiB (judgement, credence 60%). Base runtime about 8 MiB; sparse indexes at most 1 MiB; connection windows 70 x 64 KiB = 4.4 MiB; replication buffers 2 x 4 MiB; commit buffer 0.5 MiB; producer state 0.75 MiB; lease voter state about 1 MiB |
| P-B4 | Process start to `READY` after a clean shutdown (marker present) | under 10 ms | 3 to 8 ms (judgement, credence 50%): no scan; read `checkpoint.meta` and `partitions.meta` and open the WAL tail |
| P-B5 | Process start to `READY` after a crash, 64 MiB of WAL past the checkpoint | under 250 ms | 40 to 150 ms (arithmetic: CRC-32C at 2 GB/s or more with the ARMv8 instructions, B-2126, plus I/O) |
| P-B6 | Produce `acks=all`, same zone, NVMe | p50 at most 1.5 ms, p99 at most 6 ms | judgement, credence 50% |
| P-B7 | Fsync calls per second per broker at 20,000 holds per second cluster-wide | at most 1,500 | arithmetic, section 6 |

Page cache is not RSS, but the pod's memory cgroup counts it as reclaimable file cache. The pod limit is therefore 512 MiB with the 128 MiB RSS target checked separately through `caiman` stats records (Definition of done item 5) and `/proc/<pid>/status`.

These predictions are copied into `bench/primitives/predictions.json` before any measurement (DECISIONS 87.2). Results name the compiler commit, the `broker/s1` hash, flags, image ids and host (DECISIONS 73.1).

## 9. Why a fixed StatefulSet of 3, with no HPA

1. **Quorum needs a fixed set.** Voters and replicas are exactly 3 (CSPARK's fixed membership, :204). Dynamic membership is a different, harder protocol (joint consensus) and out of scope. Scaling to 2 loses fault tolerance: 2 of 2 is needed, so any loss stops writes. Scaling to 4 adds no tolerance: 3 of 4 is needed.
2. **Data has weight.** Adding a broker means copying partitions to it. During an on-sale that copy competes with the hot path for disk and network exactly when load peaks. Removing one forces leader moves and re-replication.
3. **Load does not scale with brokers here.** One partition has one leader. More brokers do not make one section faster. Throughput per broker is set by group commit (section 6), not by request count.
4. **Placement.** The StatefulSet uses `podAntiAffinity` `requiredDuringSchedulingIgnoredDuringExecution` on `kubernetes.io/hostname`, and on `topology.kubernetes.io/zone` when 3 zones exist. Each pod has a local NVMe PVC from a `local` storage class bound to its node. A `PodDisruptionBudget` sets `maxUnavailable: 1`. Pods use `OrderedReady` and a readiness probe that passes only when the broker has rejoined (all groups have `Ack` lag under 500 ms).
5. **Upgrade** is a rolling update in reverse ordinal order, one pod at a time. The SIGTERM drain (B-2412) first releases the pod's group leases, so leadership moves in milliseconds instead of a TTL.

What scales instead: gateways (HPA) and actor shards (HPA within 3 to 10). See the actor-mesh specification.

## 10. Reversal triggers

- **R-B1** Group commit latency (section 6).
- **R-B2** If the lease-based election fails a simulator invariant that a fix of the up-to-date rule does not close within two rounds, switch to a full Raft library (O3).
- **R-B3** If the shared WAL makes Fetch scans exceed 1 ms p99 for a 64 KiB range, add per-partition read caches or move to per-partition segments with a shared sync (O17).
- **R-B4** If RSS exceeds 128 MiB at the P-B3 load, the sparse index interval doubles and the tail cache halves. If it still exceeds, revisit the 500-partition target.
- **R-B5** If replay p99 exceeds 30 ms, snapshot every 250 events, or trim the idempotency table to 1,024 entries and move older ones to Postgres.

## 11. Items

| Item | Title (short) | Size | Depends |
|---|---|---|---|
| B-2401 | broker/s1 package: shared WAL, sparse indexes, windowed recovery, metadata files | M | none |
| B-2407 | broker/s1 smart-batching group commit: no timers, one fdatasync per group, ack only at durable quorum | S | B-2401 |
| B-2414 | broker/s1 idempotent Produce and producer-epoch fencing | S | B-2407 |
| B-2415 | broker/s1 CMSNAP01 snapshots, compacted index, copy-forward cleaning | M | B-2407 |
| B-2422 | broker/s1 replication: push stream, durable acks, HW, truncation | M | B-2414, B-2400 |
| B-2427 | broker/s1 election via std/lease groups, Metadata leaders, simulator checker | M | B-2422 |
| B-2430 | broker/s1 StatefulSet operations: manifests, drain, RSS and startup budgets, Colima 2-vs-1 on the real binary | M | B-2427, B-2415, B-2412 |

```mermaid
flowchart LR
    DT14["B-2401 WAL + indexes"] --> DT38["B-2407 group commit"]
    DT38 --> DT15["B-2414 idempotence + fencing"]
    DT38 --> DT18["B-2415 snapshots + compaction"]
    DT15 --> DT16["B-2422 replication 2-of-3"]
    DT13["B-2400 std/lease"] --> DT16
    DT16 --> DT17["B-2427 election + metadata"]
    DT17 --> DT19["B-2430 StatefulSet ops"]
    DT18 --> DT19
    DT04["B-2412 SIGTERM channel"] --> DT19
```

Open decisions that touch this document are O3, O4, O5, O7, O8, O11 and O17. They are listed with recommendations in `docs/design/DISTRIBUTED_ACTOR_MESH_AND_REACTOR_SCALE_SPEC.md`, section 12.
