# Broker partitions and consumer groups v1: design (lane 250)

Status: current
Area: design
Covers: broker/broker.cm, bench/loadgen2/src/main.rs, docs/research/KAFKA_MECHANISMS_MAP.md (rows 5 and 8)

Design only: nothing here is built. It answers research question R-S11 (B-526, B-527) and is recorded as DECISIONS 116.250. DECISIONS.md wins any conflict. No performance claim is made.

**Labels used below.** *verified*: a file in this worktree was read (base main 64a9df04). *probed*: a small program under the git-ignored `scratch/l250/` ran on the release binary `prototype/target/release/caiman-proto` of the main repository (built at main 7ba50946 per the orchestrator; the build commit itself is unverified here), in the interpreter and with `--run-c`, with the same output in both unless stated. *planned*: a lane goal file exists but nothing is merged (no `lanes/done` file exists for lanes 083 to 090, verified by `ls`). *unverified*: background knowledge of Kafka, not re-read in this session (no web access; KAFKA_MECHANISMS_MAP says the same of its own Kafka text).

## 1. The R-S11 answer: requirements table

Each need of KAFKA_MECHANISMS_MAP row 5 (partitions and topics) and row 8 (consumer groups) is mapped to a lane 083 to 090 goal line (file and quoted phrase, planned) or to "missing". Every "missing" row names the proposed build lane of section 9 that covers it. The column "Other planned or present" lists help from outside 083 to 090; it does not change the mapping.

| # | Need | Map row | Lane 083 to 090 goal (planned) or missing | Other planned or present | Build lane |
|---|---|---|---|---|---|
| R1 | N independent logs per topic, one directory each | 5 | `lanes/queue/085-store-layout-sweep.md`: "Open path for the on-disk layout <topic>-<partition>/ with 20-digit Kafka .log names" | AD6 (not recorded in 103.76, verified) | none (mapped) |
| R2 | A per-partition segment table held by its owner | 5 | `lanes/queue/086-segtable-index.md`: "Replace the minimal loader with the real segment table in the owner" | none | none (mapped) |
| R3 | Recovery of each partition at start-up | 5 | `lanes/queue/088-recovery-scan-footer-start.md`: "Start-up that uses footers for sealed segments and a bounded streaming scan of the active segment" | today: one `scan_file` on one file (broker.cm:924, verified) | none (mapped; run once per partition by 257) |
| R4 | More than one log owner per process: one owner riverflow per partition, started from the partition directories | 5 | missing (085 builds one loader and 086 one owner table; neither names a second owner) | today: one `spawn owner` (broker.cm, `recover_and_serve`, verified) | 257 |
| R5 | Routing a request from a session to the owner of its partition; a multi-partition Produce or Fetch split per owner and merged in request order | 5 | missing | probe P1: `Vec[Channel[Int]]` is E0111 (R-VAR-1); probe P9: a "route ring" (a channel holding one `Route` per partition) works today | 258 |
| R6 | N read handles per connection for sendfile Fetch over N partitions | 5 | partly: `lanes/queue/089-retention-delete.md`: "one segment handle per reader connection" covers one partition; N per connection is missing | probe P4: `Vec[File]` is E0111; today one read-only File per connection (`serve_with_file`, verified) | 258 |
| R7 | A topic table and a Metadata v1 response that lists N partitions per topic | 5 | missing | today `is_events` and `push_topic` serve one topic, one partition (broker.cm:82, :182, verified); lane 241 (queued) proposes variable-width Bytes keys for topic names | 259 |
| R8 | A key hash picks the partition in the test client | 5 | missing | `bench/loadgen2` sends partition 0 of one topic only (src/main.rs:310, :325, verified) | 260 |
| R9 | Cross-shard message passing and cross-shard fairness; H6 (8 partitions, one log owner each, DECISIONS 72.2) | 5 | missing | the scheduler is one thread with one FIFO run queue (runtime/rt_sched.h `rt_dispatch`, verified); multi-shard stages S-A to S-D are parked (B-316, B-317; SQUEEZE_RUNTIME section 4 decision rule, verified) | 261 (one shard only) |
| R10 | A group coordinator: per-group state machine with generations | 8 | missing | none | 262 |
| R11 | Many parked requests (JoinGroup and SyncGroup held until the phase completes) | 8 | `lanes/queue/083-timer-parked.md`: "a registry of parked requests with deadlines" (gated on AD2) | probe P8: a deadline-free FIFO registry of reply ends kept in a private channel works today | 262 (v1 without deadlines) |
| R12 | Session timeouts per member | 8 | `lanes/queue/083-timer-parked.md`: "Timers that wake an owner (scheduler timer heap)" (gated on AD2) | `net_deadline(ms)` on main (DECISIONS 114.135 N4, runtime/rt_net.h:3, verified) bounds a session's socket wait | 262 (fallback), 265 (after AD2) |
| R13 | Rebalance timeout per group | 8 | `lanes/queue/083-timer-parked.md`: "Timers that wake an owner (scheduler timer heap)" (gated on AD2) | `now()` exists with effect Clock (types.rs:5319, checker.rs:41, verified) | 262 (fallback), 265 (after AD2) |
| R14 | Background work of the coordinator (offset expiry, store flush) on events, not by polling | 8 | `lanes/queue/090-event-driven-bg.md`: "Retention and flush run on events and armed timers" (gated on AD2) | none | 265 |
| R15 | Group wire APIs: FindCoordinator, JoinGroup, SyncGroup, Heartbeat, LeaveGroup, OffsetCommit, OffsetFetch, and their ApiVersions ranges | 8 | missing | today ApiVersions v0 lists four APIs (`push_versions`, broker.cm:163, verified); ListOffsets is lane 094 (planned, outside 083 to 090) | 263 |
| R16 | An offsets store written by the broker itself | 8 | missing (085 has no internal topic or offsets file, verified) | none | 264 |
| R17 | Crash-safe replace of the offsets file | 8 | missing in 083 to 090 | lane 075 (planned): "an atomic small-file replace (write temp, sync, rename, directory sync)" | 264 |
| R18 | The load-time sweep must leave the offsets directory alone | 8 | `lanes/queue/085-store-layout-sweep.md`: "a load-time sweep of partial and unknown files only" (the offsets directory is not named, so it would count as unknown) | none | 264 |
| R19 | Acceptance with a real client library | 8 | missing | lane 095 (planned) owns the 4.3.1 image runner (AD10, DECISIONS 103.76); a local image `kafka-fenced-4.3.1:local` is present (`docker images`, verified; its contents unverified) | 266 |

**The one hidden dependency (stated once).** Rows R11 to R14 map to lanes 083 and 090, and both are gated on architect decision AD2; 083 depends on lane 082 (timed wait and non-blocking receive) and lane 092 on lane 084 (sync without stalling other riverflows). 082 and 084 are language changes with no goal file (PLAN_kafka-segmented-log.md:50, :52, :78, verified). AD2 is not recorded as decided: DECISIONS 103.76 (DECISIONS.md:1281) decides AD1, AD3, AD4, AD5, AD7, AD8, AD10 and says "Not decided here: AD2 and AD11" (verified). Since then, `try_recv` returning an Option is on main (DECISIONS 114.135 N3, verified), which is one input to AD2. The calculus timeout form R-SCP-4 is specified (CORE_CALCULUS.md:556) but does not parse today (probe P3: `timeout(10) { 1 }` is a parse error). This design does not decide AD2; section 6 gives both outcomes, and nothing in v1 waits on AD2.

## 2. Partitions and topics (map row 5)

- **Topic table.** Topics and their partition counts are fixed at start-up by a new broker argument (for example `events:8,audit:2`); no CreateTopics API and no auto-creation in v1. The table is a Bytes name list compared linearly (few topics), generalising `is_events`; lane 241's variable-width hk_ mode (planned) replaces the linear scan only if a measurement asks.
- **Layout.** Each partition is a directory `<topic>-<partition>/` with 20-digit `.log` names, as lane 085 plans (AD6). One owner opens one directory (R1 to R3); start-up recovers each partition in turn before the READY line (sequential recovery; parallel recovery needs shards).
- **Metadata v1.** For each requested topic: error 0, then N partitions, each with leader 0, replicas [0], isr [0] (today's `push_topic` shape, repeated). Unknown topics keep error 3 as today.
- **Produce and Fetch.** A request names several (topic, partition) entries. The session parses the request once, sends one owner call per entry in request order, and merges the replies in request order (today's two-pass Fetch plan per partition, generalised). Per-partition errors stay per partition (unknown partition: error 3 as today, unverified against Kafka's code for an unknown partition of a known topic).
- **Key partitioning in the test client.** loadgen2 gains `--partitions N` and `--keys K`: each record gets a key from a seeded set of K keys, and the partition is `toPositive(murmur2(key)) % N`, which is the Java default partitioner's rule for keyed records (unverified background). The broker does not partition: Kafka clients choose the partition (unverified background), so the broker only checks that it exists.
- **Fairness.** With one shard, all owners and sessions share one FIFO run queue (verified, `rt_dispatch`), so every ready owner runs in turn and each suspends at its `recv`. Cross-shard fairness and core scaling need the multi-shard runtime, which is parked behind its registered decision rule (SQUEEZE_RUNTIME section 4). H6 at one shard measures routing overhead and per-partition spread, not core scaling; no scaling claim may come from it (94.1: no thread-per-core twin).

## 3. Shard ownership (map row 5; architect decision D2)

**Baseline (A): one owner riverflow per partition.** Each partition has one owner holding its File, segment table and index, exactly today's `owner` loop with its own inbox. Sessions reach it through a route ring: a `Channel[Route]` with one `Route { part, ch }` per partition; lookup pops entries with `try_recv` and pushes each back, sending to the wanted one (probe P9, 6 of 6 replies correct in the interpreter and in C). Each session gets its own ring copy at accept (`copy_ring`, probe P9). Two other routing forms were checked: a `Vec` of channel ends is rejected with E0111 because a Vec element must be plain (probe P1, R-VAR-1), and a struct with one channel field per partition works (probe P2) but fixes the partition count at compile time.

**Alternative (B): one owner per core holding several partitions.** With one shard today, this means one owner holding all P partitions. It needs P Files in one riverflow. `Vec[File]` is E0111 (probe P4), a user type with File fields must be a `resource type` whose syntax wraps a descriptor and an unwind body (probe P6 errors E0109, then a parse error), so the only form that works today is P separate bindings or parameters (probe P7: one owner with two File parameters works). P is then fixed in the source.

**Alternative (C): one owner for all partitions, with per-partition state.** One inbox, every request carries the partition; per-partition state (next offset, index) fits in plain Bytes, but the P Files have the same container problem as B. Its ceiling is one owner's serial section for all partitions on any number of shards, so it is the control arm of H6.

| Cost, P partitions, C connections | A: owner per partition | B: owner per core (K per owner) | C: one owner for all |
|---|---|---|---|
| Channels | P inboxes (capacity 64 each, as today) plus C reply channels; C route rings of P entries (P times C channel ends) | S inboxes (S shards; 1 today) plus C reply channels | 1 inbox plus C reply channels |
| Routing per partition entry | up to P local `try_recv` plus `send` pairs (no suspend while the ring has room) | 1 send, then a branch on the partition inside the owner | 1 send, then a branch |
| Parked requests | none for Produce and Fetch in v1 (no long poll) | none | none |
| Files held (fds) | P active segment handles in owners; C times P read handles if every connection holds one per partition (R6): 8,000 at P=8 and C=1,000, so v1 opens a partition's read handle on its first Fetch and closes it with the session (fd limit unverified) | same read handles; P owner handles, fixed count in source | same as B |
| Partition independence | an append of partition i waits only for i's owner; on one shard a blocking fsync still stalls the whole thread (lane 073 spike, lane 084 question) | partitions of one owner queue behind each other, also on many shards | all partitions queue behind each other |
| Maps to shards later | 1:1 with `Place::Key(partition)` of RUNTIME_DESIGN section 9 (proposal, not built) | needs a placement per owner | cannot spread |
| What H6 measures | records per CPU-second and instructions per Produce at P=8 against P=1 (route ring cost), per-partition throughput spread; on shards (later) the core-scaling curve | same records per CPU-second at one shard; latency coupling (p99 of partition i under load on partition j) | the flat line H6 is compared with |

**Choice: A**, with the route ring as the v1 routing form. Reason: it keeps one log owner per partition (72.2 H6 as written), it is the only option that maps to per-partition placement when shards exist, and it is expressible today without a language change. Trade-off accepted: routing costs up to P channel operations per partition entry and P times C channel ends in memory; lane 261 measures it.

## 4. Consumer groups v1 (map row 8)

- **Scope.** The classic group protocol with client-side assignment (the group leader client computes the assignment; unverified background). KIP-848 (broker-side assignment, unverified) is out of v1. Static membership, DescribeGroups, ListGroups, DeleteGroups and transactional offset commits are out of v1.
- **One broker, one coordinator.** FindCoordinator always names this broker (node 0, its host and port). One coordinator riverflow owns every group's state and the offsets store (owner-holds-File, AD4). A riverflow per group was rejected: routing to an unbounded number of group channels has the same container problem as section 3, with no fixed bound.
- **Group state** lives in plain Bytes inside the coordinator: per group its id, state, generation, protocol type and name, leader, member list (member id, client id, session and rebalance timeouts, last-seen time, metadata and assignment bytes). Group ids are variable-width strings: lane 241's variable-width hk_ table (planned) is the index; a linear scan is the fallback if 241 has not merged.
- **Sessions.** A session that receives a group request sends it to the coordinator with its reply channel and waits on that one channel, as it waits for a partition owner today. A session handles one request at a time (today's `serve` loop is sequential, verified), so at most one coordinator reply is outstanding per session and a reply `send` into a capacity-1 reply channel never blocks the coordinator, even when the session has died.
- **API numbers and versions** (unverified background): FindCoordinator 10, JoinGroup 11, Heartbeat 12, LeaveGroup 13, SyncGroup 14, OffsetCommit 8, OffsetFetch 9. Lane 263 picks the version ranges by what the client in the local image negotiates through ApiVersions; it does not fetch a spec.

## 5. The coordinator state machine (map row 8; architect decision D3)

State names follow the classic protocol (unverified background). Error names are Kafka's (codes unverified; lane 263 checks them against the client).

| State | Event | Action | Next state | Timers | Generation |
|---|---|---|---|---|---|
| Empty | JoinGroup (new member) | assign a member id (as the negotiated version requires, unverified), record the member, park the reply | PreparingRebalance | arm the group's rebalance timer | unchanged |
| PreparingRebalance | JoinGroup (new or known member) | record or refresh the member, park the reply; when every known member has joined, complete the join (row below) | PreparingRebalance or CompletingRebalance | refresh that member's session deadline | unchanged until completion |
| PreparingRebalance | join complete (all joined) or rebalance timer fired | drop members that did not rejoin; pick the leader (first joiner) and the common protocol; answer every parked JoinGroup (the leader's reply carries the member list) | CompletingRebalance, or Empty when no member is left | disarm the rebalance timer; arm a session timer per member | +1 |
| PreparingRebalance | Heartbeat (current generation) | reply REBALANCE_IN_PROGRESS | PreparingRebalance | refresh that member's session deadline | unchanged |
| CompletingRebalance | SyncGroup from a follower | park the reply | CompletingRebalance | refresh session deadline | unchanged |
| CompletingRebalance | SyncGroup from the leader (current generation) | store the assignments; answer the leader and every parked SyncGroup with its own assignment | Stable | refresh session deadline | unchanged |
| CompletingRebalance or Stable | JoinGroup, LeaveGroup, session expiry, or the member's connection closed | remove or refresh the member; answer parked SyncGroups with REBALANCE_IN_PROGRESS | PreparingRebalance, or Empty when no member is left | arm the rebalance timer | unchanged (it moves at the next completion) |
| Stable | Heartbeat (known member, current generation) | reply 0 | Stable | refresh session deadline | unchanged |
| Stable | OffsetCommit (known member, current generation) | write the offsets store; reply after the write is durable under the broker's policy | Stable | refresh session deadline | unchanged |
| Empty | OffsetCommit with generation -1 (standalone consumer) | write the store; reply after it is durable | Empty | none | unchanged |
| CompletingRebalance | OffsetCommit | reply REBALANCE_IN_PROGRESS | CompletingRebalance | none | unchanged |
| any | a member-scoped request with an unknown member id | reply UNKNOWN_MEMBER_ID, change nothing | same | none | unchanged |
| any | a member-scoped request whose generation is not the current one | reply ILLEGAL_GENERATION, change nothing | same | none | unchanged |
| any | OffsetFetch | read the store | same | none | unchanged |
| any | the parked registry is full | refuse the JoinGroup or SyncGroup with a retriable error (choice in lane 262) | same | none | unchanged |

**Generation rule.** Each group has an Int generation. It increases by exactly 1 each time a join phase completes (PreparingRebalance to CompletingRebalance or to Empty). Every member-scoped request carries (member id, generation); a request with another generation changes nothing. The generation is stored with the group's offsets (section 7); after a restart a group starts Empty at the stored generation plus 1, so a commit from a member of the generation before the crash is refused.

**Parked registry (v1).** Parked JoinGroup and SyncGroup reply ends are kept in the coordinator's own bounded channel, tagged by group and member, and drained with `try_recv` when a phase completes; entries of other groups are pushed back (probe P8: the right replies, 1 entry left, same output in the interpreter and in C). Its capacity is the bound on parked requests (fixed in lane 262); the coordinator counts entries so its own `send` never blocks. The cost is one pass over the parked entries per completed phase. Lane 083's registry (planned, with deadlines) replaces it after AD2 if lane 265 runs.

## 6. Session timers (map row 8), and the two outcomes of AD2

The coordinator needs two deadlines: a session deadline per member and a rebalance deadline per group.

- **AD2 decided for a timed wait (the 083, 082 path).** The coordinator waits on its inbox with a deadline equal to its earliest armed timer (lane 083's timer heap, planned), so expiry and rebalance timeouts fire on time even when no request arrives. Lane 265 switches v1 to this. Group commit and long poll share the machinery (PLAN AD2 text).
- **AD2 not decided, or decided against a timed wait (v1 fallback, event-clocked timers).** The coordinator keeps last-seen times and reads `now()` on every event; each event first expires every overdue member and group, then is handled. Liveness without any coordinator timer comes from the sessions: a group member's session calls `net_deadline(session timeout)` before each socket read (DECISIONS 114.135 N4, on main), and a read that passes the deadline sends MemberLost to the coordinator and closes the connection. A session whose connection closes sends MemberLost too. So every overdue member produces an event within its own session timeout, and a stuck rebalance resolves at the next such event. Divergences (labelled): Kafka keeps the connection open after a session expiry (unverified), and expiry is detected up to one session timeout late in the worst case. The interpreter has no sockets (`net_deadline` only checks its argument there, 114.135), so these tests run in C only, on the test clock of lane 081 (planned).

STOP RULE check: the design proceeds without deciding AD2, because the fallback needs only `now()`, `net_deadline` and `try_recv`, all on main. If lane 262's expiry check fails (section 8), the groups track stops at the AD2 dependency instead of building its own timer.

## 7. The offsets store (map row 8)

| Option | What it is | Cost in Caiman terms | Verdict |
|---|---|---|---|
| (a) Internal compacted topic `__consumer_offsets` | the coordinator appends a record keyed (group, topic, partition) to a partition log it owns; start-up replays it; compaction keeps the latest record per key (Kafka's way, unverified) | needs row 4 compaction (cost L, Pri-P 5 in the map), a background rewrite next to appends, and a second log owner type; reuses 085 to 089 | rejected for v1; reopen on the trigger below |
| (b) One offsets file per group, replaced whole | `<data>/__offsets/<hex of group id>.off`: magic, CRC-32C, generation, then (topic, partition, offset, metadata) entries; written by lane 075's atomic small-file replace | per commit: one temp write, 2 fsyncs (file and directory) and one rename under policy fsync, none under policy none; file size grows with the group's partitions only; one open-write-close per commit (no fd held) | **chosen** |
| (c) One append-only offsets journal plus a snapshot | each commit appends a CRC'd record; start-up replays it with the torn-tail rule of 088; a snapshot by atomic replace truncates it | 1 append and 1 fsync per commit (can batch); a second recovery path and a snapshot trigger | the fallback if (b) is too slow |

Choice (b): smallest new code, no compaction, the recovery rule is "read the file, check the CRC", and crash safety is lane 075's replace. The coordinator owns the directory; lane 085's sweep must skip `__offsets/` (R18), which lane 264 handles by placing it outside the partition directories' name pattern and checking that the sweep leaves it. Commits are acknowledged only after the replace completes under the broker's durability policy (13.9).

## 8. Test plan

Per build lane, the checks are fixed in its goal file before work. The acceptance test of the whole track (lane 266) uses a real client library without fetching anything: the Java consumer and tools inside the local image `kafka-fenced-4.3.1:local` (present, verified; that it ships `kafka-console-consumer.sh` and `kafka-consumer-groups.sh` is unverified until lane 266 lists the image). librdkafka and the Python clients are not installed (verified: `import confluent_kafka` and `import kafka` fail, no `kcat`). Scenario: a topic with 8 partitions filled by loadgen2 with keys; two console consumers in one group each receive a disjoint subset whose union is every record; stopping one moves all 8 partitions to the other within the session timeout plus one rebalance; restarting from committed offsets re-delivers nothing before the last committed offset (at-least-once). The group tests on the test clock (lane 081) check: expiry of a silent member is detected within its session timeout plus one heartbeat interval; every parked request is answered exactly once; a stale generation never changes state.

## 9. Proposed build lanes (rows only; no goal file is written)

Free numbers were listed right before this table with `for n in $(seq 257 281); do ls lanes/queue/$n-* lanes/done/$n-* 2>/dev/null; done` (empty output: all 25 free in this worktree). Lanes 251 and 252 may also claim this range; the merge train renumbers on a clash.

| Lane | Title | Size | Depends on | Map row | Covers |
|---|---|---|---|---|---|
| 257 | Multi-owner store: one owner riverflow per partition, start-up over the partition directories, topic argument | M | 085, 086, 088 (planned) | 5 | R4 (and runs R1 to R3 per partition) |
| 258 | Partition routing: route ring per session, multi-partition Produce and Fetch split and merged in request order, read handles opened on first Fetch | M | 257 | 5 | R5, R6 |
| 259 | Topic table and Metadata v1 with N partitions per topic | S | 257; 241 only if names move to hk_ | 5 | R7 |
| 260 | loadgen2 keys and partitions: `--partitions`, `--keys`, murmur2 positive modulo, verify mode over N partitions | S | none (end to end with 258, 259) | 5 | R8 |
| 261 | H6 at one shard: 8 partitions, one owner each, against 1 partition; instructions per request, records per CPU-second, per-partition spread (72.2 methodology; no scaling claim) | S | 258, 259, 260 | 5 | R9 (core scaling stays behind B-316) |
| 262 | Group coordinator v1: state machine of section 5, generations, parked registry in a channel, event-clocked timers and session `net_deadline` | M | 241 (group-id keys; linear fallback), 081 (test clock) | 8 | R10, R11, R12, R13 (fallback) |
| 263 | Group wire APIs: FindCoordinator, JoinGroup, SyncGroup, Heartbeat, LeaveGroup, OffsetCommit, OffsetFetch, ApiVersions ranges from the local client | M | 262; 094 (ListOffsets) | 8 | R15 |
| 264 | Offsets store v1: per-group file by atomic replace, generation stored, recovery, sweep exclusion | M | 075, 262; 085 for the sweep | 8 | R16, R17, R18 |
| 265 | Coordinator timers after AD2: replace event-clocked timers with lane 083's heap and registry; offset expiry on lane 090's events | S | 083, 090 (both gated on AD2), 262 | 8 | R12, R13, R14 (AD2 outcome 1) |
| 266 | Acceptance: Java consumer group from the local 4.3.1 image, scenario of section 8 | M | 095, 258, 259, 263, 264 | 8 (and 5) | R19 |

Order: 260 can start at once; 257 to 259 after lanes 085, 086 and 088 merge; 262 needs only 081 (and 241 or the fallback), so the groups track can start before partitions; 266 is last.

## 10. Probes (scratch/l250, not committed)

| Probe | Program | Result |
|---|---|---|
| P1 | `var v: Vec[Channel[Int]] = []` | E0111: a Vec element holds only plain types (R-VAR-1) |
| P2 | struct with two channel fields, two owners, route by partition | 0, 1001, 2, 1003 in the interpreter and in C |
| P3 | `let r = timeout(10) { 1 };` | parse error: R-SCP-4 has no surface form today |
| P4 | `var v: Vec[File] = []` | E0111 (`unique File` is not plain) |
| P5 | `try_recv` on an empty, then a filled channel | -1, then 7 |
| P6 | a type with two File fields | E0109 (counted, then unique), then a parse error as `resource type` (it needs `closes` and an unwind body) |
| P7 | one owner with two File parameters, served by partition | works in both; sizes differ (interpreter 0 and 0, C 0 and 3), as the interpreter's disk is not the host file (unverified reason) |
| P8 | parked reply ends in a private channel, tagged by group, drained by `try_recv` | 1, 501, 502, 0, 907 in both |
| P9 | route ring of 4 owners, per-session copy, 6 keyed calls and shutdown | 0, 3001, 2002, 1003, 4, 3005 in both, exit 0 |
