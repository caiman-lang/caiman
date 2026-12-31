# std/cspark: plan protocol, column batches, shuffle and spill, leases, and the benchmark ladder (B-2391, B-2373)

Status: current
Area: stdlib
Covers: std/cspark/, std/stream.cm, std/streamstore.cm, std/obs.cm, std/data.cm

**Date:** 2026-12-27. **Supersedes:** none. **Base:** `9929f756f` (origin/main). **Items:** B-2391 (engine and protocol, implemented in `std/cspark/`, see `docs/spec/STD_CSPARK.md`) and B-2373 (benchmark ladder, depends on T0-08 and B-2372). **Uses:** B-2392 (`docs/design/HASH_MEM_SWISSTABLE_FASTPATH_SPEC.md`) for hashing, tables and radix bits; B-1013 (`float_bits`) for `FLOAT64` columns.

This design specifies `std/cspark/` (protocol, column batches, vectorized operators, spill, leases, HTTP Range reader, and Prometheus metrics) and the B-2373 benchmark ladder. Facts about the base repository name a `file:line` on the base commit; API specification of the landed package lives in `docs/spec/STD_CSPARK.md`. Performance numbers in section 9 are pre-registered predictions or budgets, never results.

Glossary for the owner. A *plan* is the description of a query as data: read this, filter that, group by this key. A *DAG* is the plan's graph of operators. A *shuffle* moves rows between workers so that all rows with the same key meet on one worker. To *spill* is to write part of the working state to disk when memory is full, and read it back later. A *lease* is a time-limited right to work on one piece of the job. An *epoch* is a number that grows each time that right changes hands; *fencing* means work stamped with an older epoch is refused. *CAP*: when the network splits, a system keeps either consistency (C) or availability (A). This design picks C: a cut-off worker stops rather than risk a wrong answer. *HPA* is Kubernetes' Horizontal Pod Autoscaler, which adds or removes workers based on a metric.

## 0. What we claim, and what we do not

- The claim allowed by `docs/design/DATA_INFRA_VISION.md:97` is "a Spark-class engine for a subset", never "a Spark replacement". The advantage must be shown on "footprint, tail latency, and startup" (`:98`). This design adds "for a declared subset, with no JVM in the process", which is a fact about the build and not a speed claim.
- **Correction to the item text.** B-2391 and the session prompt quote "without JVM overhead" from section 6 of DATA_INFRA_VISION. Section 6 is "Risks", and that phrase is not in the file. This document uses the wording of `:97-98`.
- Speed comparisons follow DECISIONS 62.3 and 73.1: "C via gcc -O2", paired runs, full provenance. Comparisons with x86_64 Go, Rust or Spark wait for P4 (T0-08).
- The subset is the seven operators of section 3 over the six column types of section 4. A plan outside the subset is refused with a typed error. Nothing silently falls back.

## 1. Audit: what exists, what is missing, what contradicts

| # | Fact | Where |
|---|---|---|
| A1 | D-A: "Plans are data. Code ships as one binary." Every node runs the same binary, user code is compiled in, and there is "no closure shipping". | `docs/design/DATA_INFRA_VISION.md:49-52` |
| A2 | D-C: columns are Arrow-compatible; the column layout is a data format, so changing it later breaks stored segments and exchanges. D-D asks for a schema version. | `docs/design/DATA_INFRA_VISION.md:59-65` |
| A3 | Stages: S3 is a single-node columnar engine (TPC-H subset against Spark on one node, "including losses"); S4 is distributed batch with recovery by recomputation under node loss; S5 is operated under Kubernetes. | `docs/design/DATA_INFRA_VISION.md:86-91` |
| A4 | **No gRPC or protobuf in std.** `std/grpc`, `std/grpc_ipc` and `std/protobuf.cm` do not exist. std has HTTP/2 framing, a connection state machine and HPACK under `std/h2/` (`frame.cm`, `fsm.cm`, `hpack.cm`, `huffman.cm`). gRPC and protobuf are a draft spec (B-2339 to B-2352; unary B-2350, streaming B-2351) plus a hand-written demo in `examples/wire_stack_proto_tw16/`. | `docs/design/PURE_CAIMAN_H2_GRPC_PROTOBUF_SPEC.md:3`, `:287-291`, `:312-328` |
| A5 | **Arenas are not bump allocators and cannot be reset.** `rt_bytes_new_in` makes one pooled heap block per allocation, `rt_arena_free` walks every block, and no reset API exists. An arena allocation measured 167-175 instructions against 129 for the heap: arenas buy a lifetime and a budget, not speed. Budget exhaustion stops the riverflow (R-REG-8). | `runtime/rt_arena.h:118`, `:159`; `docs/design/ARENA_SOUNDNESS_DESIGN.md:82`; `docs/spec/CORE_CALCULUS.md:138-146` |
| A6 | **Contradiction:** the H2 spec says the arena is a "bump arena and frees in O(1)". A5 shows that is false for the current runtime. To be recorded as a BACKLOG item by the next session allowed to edit BACKLOG.md (this session's diff is limited to design docs and the relay tree). | `docs/design/PURE_CAIMAN_H2_GRPC_PROTOBUF_SPEC.md:81` |
| A7 | `std/streamstore.cm`: the CMSNAP01 frame is u32 size, u32 CRC-32C over the rest, then ten big-endian u64 fields (magic, format, gen, partition, resume, input_chk, cfg_digest, rule_digest, nrec, state_len), then the state. Two ping-pong snapshot slots, replaced through `file_replace` (temporary file, sync, rename, directory sync). Survives `kill -9`; durability across power loss is not claimed. One writer per directory (`dir_lock`). | `std/streamstore.cm:18-24`, `:172-227`, `:277`, `:358`, `:526-546` |
| A8 | `std/obs.cm`: one registry `Bytes` of 1 to 64 metrics, counters, gauges and histograms, Prometheus text 0.0.4. **No labels** except `le`, **no lag metric**, and **no `/metrics` helper in std** (a test app serves one). | `std/obs.cm:395`, `:581-650`, `:743-746`; `prototype/tests/host/obs_349_server.cm:1-34` |
| A9 | `std/csv.cm` and `std/jsonstream.cm` take `(chunk, off, n)` byte ranges into a borrowed `Bytes`, keep their state in one `Bytes`, and allocate nothing per row when the output buffer is reused. | `std/csv.cm:51`, `:81`, `:217`, `:522`, `:742`; `std/jsonstream.cm:64`, `:89`, `:654` |
| A10 | **No HTTPS client helper and no DNS.** `hn_request` sends extra header lines (so `Range:` is possible) over plaintext TCP. `hn_get` takes a dotted-quad IPv4 address and caps the body at 1 MiB. `std/tls/tls.cm` gives a client session over memory BIOs (C engine only). No resolver builtin exists. | `std/httpnet.cm:361-372`, `:497-501`; `std/tls/tls.cm:77-388` |
| A11 | **No lease, epoch or fencing code in std.** `dir_lock` "is not a lease: a holder that hangs holds it". | `docs/spec/STD_BUILTINS.md:204` |
| A12 | **No program-visible SIGTERM.** The runtime handles SIGTERM only to write its profile, heap dump and allocation reports. | `docs/spec/PROFILING.md:18`; `docs/spec/DEBUG_HEAP.md:43` |
| A13 | No builtin reads the bits of a `Float`; B-1013 (active) adds `float_bits` and `float_from_bits`. | `std/mlscore.cm:28`; relay B-1013 |
| A14 | `std/stream.cm` keeps keyed per-key state in one fixed `Bytes` with idle eviction by event time, and `ss_snapshot` stores it. It is a streaming engine, not a batch one, and cspark reuses its snapshot codec, not its table. | `std/stream.cm:1-11`, `:234`, `:630-670`, `:829`; `std/streamstore.cm:533` |

## 2. Shape of the engine

```mermaid
flowchart LR
    C["client: PlanProto"] -->|CSPK frame or gRPC| W1["worker 0 (voter)"]
    W1 <-->|leases, commits| W2["worker 1 (voter)"]
    W1 <-->|leases, commits| W3["worker 2 (voter)"]
    W4["workers 3..9 (non-voters)"] -->|acquire, commit| W1
    W1 --> D[("chunk outputs, spill runs: CMSNAP01 frames")]
    S3[("public object store over HTTPS Range, or local fixture")] --> W1
    P["Prometheus /metrics"] --> H["K8s HPA"]
```

- **Zero master.** There is no driver process. Every pod runs the same binary (D-A). The first three StatefulSet ordinals are also *voters*: they replicate the lease and commit table (section 7). Any worker can take a plan: it plans the stages and publishes the work units (chunks) as lease records.
- **Units of work.** A stage is the part of a plan between two `ExchangeShuffle` nodes. A *chunk* is a stage-0 input byte range (64 MiB by default) or a stage-k shuffle partition. Each chunk is leased, run and committed once (section 7).
- **Recovery by recomputation** (A3, S4). A lost chunk is run again under a higher epoch. Outputs are read only through a commit record, so a dead or cut-off worker's partial files are never read.

## 3. PlanProto v0: the plan as data

### 3.1 Schema (proto3 text; encoded with `std/protobuf` once B-2339 lands, and until then with a hand-written proto3 subset codec in `std/cspark/plan_proto.cm`: varint, zigzag, length-delimited only)

```proto
syntax = "proto3";
package caiman.cspark.v0;

message Plan { uint32 version = 1; bytes plan_digest = 2; Rel root = 3; Budget budget = 4; uint64 deadline_ms = 5; }
message Budget { uint64 memory_bytes = 1; uint32 batch_rows = 2; uint32 fanout_bits = 3; uint64 chunk_bytes = 4; }
message Rel { oneof kind { Scan scan = 1; Filter filter = 2; Project project = 3; HashAggregate aggregate = 4;
                           HashJoin join = 5; ExchangeShuffle exchange = 6; Sink sink = 7; } }
message Scan { Source source = 1; Schema schema = 2; Format format = 3; CsvOptions csv = 4; }
message Source { oneof kind { string local_path = 1; HttpRange http = 2; } }
message HttpRange { string host = 1; uint32 port = 2; string target = 3; bool tls = 4; uint64 object_bytes = 5; }
message CsvOptions { uint32 delimiter = 1; bool header = 2; uint32 max_field = 3; }
enum Format { FORMAT_UNSPECIFIED = 0; CSV = 1; NDJSON = 2; CSPARK_BATCH = 3; }
message Filter { Rel input = 1; Expr predicate = 2; }
message Project { Rel input = 1; repeated Expr exprs = 2; repeated string names = 3; }
message HashAggregate { Rel input = 1; repeated uint32 group_keys = 2; repeated Agg aggs = 3; AggPhase phase = 4; }
message Agg { AggFn fn = 1; uint32 column = 2; }
enum AggFn { AGG_UNSPECIFIED = 0; COUNT = 1; SUM = 2; MIN = 3; MAX = 4; MEAN = 5; }
enum AggPhase { PHASE_UNSPECIFIED = 0; PARTIAL = 1; FINAL = 2; SINGLE = 3; }
message HashJoin { Rel build = 1; Rel probe = 2; repeated uint32 build_keys = 3; repeated uint32 probe_keys = 4; JoinType type = 5; }
enum JoinType { JOIN_UNSPECIFIED = 0; INNER = 1; LEFT_SEMI = 2; LEFT_ANTI = 3; }
message ExchangeShuffle { Rel input = 1; repeated uint32 keys = 2; uint32 partition_bits = 3; }
message Sink { Rel input = 1; oneof kind { string local_path = 2; bool collect = 3; } Format format = 4; }
message Expr { oneof kind { uint32 column = 1; Literal literal = 2; Call call = 3; } }
message Call { uint32 function_id = 1; repeated Expr args = 2; }
message Literal { oneof v { int64 i64 = 1; bool b = 2; bytes utf8 = 3; double f64 = 4; } }
message Schema { uint32 schema_version = 1; repeated Field fields = 2; }
message Field { string name = 1; Type type = 2; bool nullable = 3; uint32 scale = 4; }
enum Type { TYPE_UNSPECIFIED = 0; INT64 = 1; BOOL = 2; UTF8 = 3; DATE32 = 4; TIMESTAMP_MS = 5; DECIMAL64 = 6; FLOAT64 = 7; }
```

- **No closures, ever** (A1). `Call.function_id` names an entry of a closed table compiled into the binary. Ids 1 to 999 are std's: 1 `eq`, 2 `ne`, 3 `lt`, 4 `le`, 5 `gt`, 6 `ge`, 7 `and`, 8 `or`, 9 `not`, 10 `add`, 11 `sub`, 12 `mul`, 13 `div`, 14 `is_null`, 15 `starts_with`, 16 `substr`, 17 `date_trunc_day`. Ids from 1000 come from the user's static `Registry[Int, F]`, an identity feature (AGENTS.md, DECISIONS 103.26 item 2). An unknown id refuses the plan.
- `DECIMAL64` is an `Int64` of minor units with a fixed `scale` (TPC-H prices as cents; 1BRC temperatures as tenths, the usual 1BRC encoding). `FLOAT64` is accepted only once B-1013 ships `float_bits` (A13); until then a plan using it is refused with `Unsupported`.
- The decoded plan is a flat node table in topological order (children first), not a recursive value: `Vec[Node]` where `enum Node { Scan(ScanNode), Filter(FilterNode), Project(ProjectNode), Aggregate(AggNode), Join(JoinNode), Exchange(ExchangeNode), Sink(SinkNode) }` and children are node indexes. The executor's `match` on `Node` is exhaustive, so a new operator cannot be forgotten (identity feature 1). Expressions compile into a small stack bytecode that runs one operation over a whole column at a time.
- Errors: `enum PlanError { Malformed(Int), Unsupported(Int, Int), UnknownFunction(Int), TypeMismatch(Int), Cycle, Budget }`, where the payloads are a byte offset, or a node index and a field number. Decoding never stops the program on bad input.

### 3.2 Mapping to Substrait and Spark Connect (the subset only)

| cspark | Substrait relation | Spark Connect `Relation` | Not covered (refused) |
|---|---|---|---|
| `Scan` | `ReadRel` (local files) | `Read` (`DataSource`) | Parquet, ORC, schema inference |
| `Filter` | `FilterRel` | `Filter` | subqueries |
| `Project` | `ProjectRel` | `Project` | window functions |
| `HashAggregate` | `AggregateRel` | `Aggregate` (`GROUPBY`) | `ROLLUP`, `CUBE`, distinct aggregates |
| `HashJoin` | `HashJoinRel` | `Join` (inner, left semi, left anti) | outer joins, non-equi joins |
| `ExchangeShuffle` | `ExchangeRel` (scatter by fields) | `Repartition` by expression | range partitioning |
| `Sink` | `WriteRel` | `WriteOperation` | table catalogs |

A translator from a Substrait or Spark Connect plan into PlanProto is a separate tool and not part of v0. The table fixes the meaning, so the translator stays mechanical.

### 3.3 Transport

- **v0, now:** CSPK frames over TCP (`tcp_connect`, `tcp_read`, `tcp_write`). Frame = `u32 length | u32 crc32c(kind..end) | u16 kind | u16 version (0) | body`, all big-endian, maximum 16 MiB. Kinds: 1 `SubmitPlan`, 2 `PlanAccepted`, 3 `PlanRefused`, 4 `BatchChunk`, 5 `JobDone`, and 16 to 23 for the lease messages of section 7.2. The body is the proto3 encoding.
- **v1, after B-2350 and B-2351:** the same messages as a gRPC service `caiman.cspark.v0.CSpark` with `ExecutePlan(Plan) returns (stream BatchChunk)` (server streaming, like Spark Connect's `ExecutePlan`) and the lease service as unary calls. The message bodies do not change.

## 4. ColumnBatch v0: one slab `Bytes`, Arrow-shaped, recycled in O(1)

### 4.1 Layout

```
[0,8)    magic   "CMCB0001" as an Int (4849623969316220977 is CMSNAP01; CMCB0001 = 4849606325303259185)
[8,16)   schema_version (D-D)        [16,24) rows        [24,32) columns c
[32,40)  slab bytes used             [40,48) flags: bit 0 = values big-endian (1 in v0)
[48,64)  reserved, 0
[64, 64 + 32c)  column directory, 32 bytes per column:
                type tag | validity offset (0 = no nulls) | offsets offset (UTF8 only, else 0) | values offset
buffers, each at a 64-byte aligned offset inside the slab (Arrow alignment):
  validity  ceil(rows / 8) bytes; bit i of the buffer is row i, least significant bit first (Arrow bit order)
  offsets   (rows + 1) x 4-byte offsets (Arrow Utf8), first 0, non-decreasing
  values    INT64, DECIMAL64, TIMESTAMP_MS, FLOAT64: 8 bytes; DATE32: 4 bytes; BOOL: bit-packed like validity; UTF8: the data bytes
```

- **Recycling is O(1) with no arena.** A batch lives in one slab made once with `bytes_with_cap(cap)`, cleared with `bytes_clear` (length 0, capacity kept, R-BYT-10), and refilled. Because of A5, the arena is used only as the hard budget guard around an operator's scratch, never for batch memory. Each operator owns a fixed ring of `k` slabs (default 4), so batch memory is `k x cap` per operator: constant, allocated at start.
- **Byte order (owner decision O3).** Arrow buffers are little-endian. Caiman's fast readers are big-endian builtins (`bytes_get_be`, R-BYT-7); the only little-endian reader is `bd_le`, a byte loop (`std/data.cm:515`), roughly 10 to 20 times slower per value (judgement). v0 therefore keeps Arrow's *shape* (bitmaps, offsets, alignment, buffer order) with big-endian values, and declares that in the schema flag. Arrow IPC's `Schema.endianness` field can say `Big`; an export to the C Data Interface (VALUE_LAYOUT L6) byte-swaps once on the way out. **Recommendation:** accept v0 as big-endian. **Reversal trigger:** a builtin little-endian reader pair (`bytes_get_le`/`bytes_put_le` at a constant width) lands, and v1 of the batch schema (a new `schema_version`) switches to little-endian. Whether Arrow C++ readers byte-swap a big-endian IPC stream on read by default is (unverified).
- Batch size: 4096 rows by default (`Budget.batch_rows`). The slab capacity is computed from the schema with a fixed average for `UTF8` (64 bytes per value); a batch that does not fit is closed early, never grown.

## 5. Operators (pure Caiman, `std/cspark/ops.cm`)

| Operator | Algorithm | Memory | Allocations per row |
|---|---|---|---|
| `Scan` CSV/NDJSON | `csv_feed`/`csv_next` or `jsr_feed`/`jsr_next` over 8 MiB reads (A9). A split `[s, e)` owns the records whose first byte lies in `[s, e)`: it skips to the first record start at or after `s` (unless `s == 0`) and reads past `e` to finish its last record. | 2 x 8 MiB read buffers plus the reader state | 0 |
| `Filter` | the predicate bytecode makes a selection vector (`Vec[Int]` of row numbers, reused); downstream operators read through it | `batch_rows x 8` | 0 |
| `Project` | column bytecode writes into the next slab | one slab ring | 0 |
| `HashAggregate` | B-2392 `hk_` v2 keyed by the group key's encoded bytes. `hk_upsert_slice` (or `hk_upsert_int`) gives a dense entry index `e`; the aggregates are columnar accumulators `acc_j[e]`. `PARTIAL` before a shuffle, `FINAL` after. | fixed `M` entries (section 6.2) | 0 |
| `HashJoin` | Build: `hk_` v2 maps the key to the first build row; a `Vec[Int]` holds the next row with the same key. Probe: `hk_find_slice` per probe row. Inner, left semi and left anti only. Grace partitioning when the build side does not fit (section 6). | fixed | 0 on the probe side |
| `ExchangeShuffle` | `p = hash_partition(bytes_hash64(key bytes), bits, 0)`, with bits 63..58 (the radix field of B-2392 section 5.2). Rows are appended to `2^bits` partition slabs, each flushed as one CMSNAP01 frame when full. | `2^bits x 256 KiB` write buffers | 0 |
| `Sink` | CSV or CSPARK_BATCH frames to a per-(chunk, epoch) temporary file, made visible only by the commit (section 7) | one slab | 0 |

The hash used for partitioning and the one used by the tables are the same CH64 value split into disjoint bits, so a per-partition table built after a shuffle never clusters (B-2392 section 5.2).

## 6. Memory governor and the radix hash-partitioned spill

### 6.1 Rules

- Every byte is accounted before the run starts: slab rings, read buffers, shuffle buffers and tables are sized from `Budget.memory_bytes`. Nothing grows in the hot path; `mi_` and `hk_` tables have a fixed capacity (B-2392). An OOM kill is therefore not a normal outcome: a design error shows up as an `arena budget exceeded` stop on the operator's guard (R-REG-8), with a message that names the budget.
- **Spill trigger:** the table holds `M` entries, or the governor's count reaches 75% of `B` (the threshold in B-2391's note), whichever comes first.

### 6.2 Budget of one 256 MiB pod (cgroup limit, `--memory-swap` equal to `--memory`)

| Part | Bytes | Note |
|---|---|---|
| binary, runtime, stacks | 12 MiB | (judgement; measured in the first ladder cell) |
| input read buffers | 16 MiB | 2 x 8 MiB |
| slab rings | 16 MiB | 4 operators x 4 slabs x 1 MiB |
| shuffle and spill write buffers | 16 MiB | 64 partitions x 256 KiB |
| aggregation or join table | 150 MiB | `hk_` v2 fixed `kw = 8`: 8 + 8 + 8 (entry) + 2 x (1 + 4) (control and index at `S = 2M`) = 34 bytes, plus 32 bytes of accumulators = 66 bytes per group, so `M` is about 2.38 million groups |
| headroom | 46 MiB | page cache is outside this count; the cgroup counts it, and the reclaim of clean pages is what keeps it out of an OOM |

### 6.3 State machine (one aggregation or join build, per chunk)

```mermaid
stateDiagram-v2
    [*] --> Build
    Build --> Flush: table full or 75% of B
    Flush --> Build: entries written to 64 runs by bits 63..58, table cleared (O(S))
    Build --> Emit: input done and nothing spilled
    Build --> FlushLast: input done and something spilled
    FlushLast --> Merge
    Merge --> Emit: partition p fits (re-aggregate runs of p into a fresh table)
    Merge --> Repartition: partition p still too big
    Repartition --> Merge: runs of p re-split by the next 6 bits (level + 1, at most 3)
    Emit --> [*]
    Build --> Abort: lease lost
    Merge --> Abort: lease lost
    Abort --> [*]: delete this epoch's runs
```

- **Run files reuse the CMSNAP01 codec without changing it** (A7): `ss_snap_encode(w, st, partition, gen, resume, input_chk, cfg_digest, rule_digest, nrec)` with `partition = radix id + 256 x level`, `gen` = run number, `resume` = input byte cursor, `input_chk` = CRC-32C of the input consumed, `cfg_digest` = the low 32 bits of `plan_digest`, `rule_digest = 0`, `nrec` = entries, and `st` = one ColumnBatch slab of encoded keys and accumulators. `ss_snap_decode(b, cfg_digest)` refuses a run from another plan. Paths are `spill/<job>/<stage>/<chunk>.<epoch>/L<level>-P<part>-R<run>.cms`, unique per (chunk, epoch), so the one-writer rule of `file_replace` holds without a lock.
- **Depth.** Level 0 uses bits 63..58; levels 1 to 3 use 57..52, 51..46 and 45..40. That gives at most 2^24 partitions, and the bits never meet the table's slot bits (B-2392 section 5.2). A partition that still does not fit at level 3 is a single-key skew. For an aggregate that cannot happen, since one key is one entry. For a join it falls back to a block nested-loop join over the build runs of that key, which is bounded memory and slow, and is counted in the report (`skew_fallbacks`).

### 6.4 The 40:1 case (10 GB in 256 MiB)

The case is TPC-H-shaped `lineitem JOIN orders` at SF10 with an order-level rollup: 60 million `lineitem` rows and 15 million orders.

- Aggregating by `orderkey` needs about 15M x 66 B = 0.99 GB of state, against `M` of about 2.38M per table, so the table flushes about 7 times.
- Each of the 64 level-0 partitions then holds about 234k groups (15.5 MB), which fits with no level 1.
- The join's build side (orders, about 15M x 24 B plus table overhead, roughly 0.6 GB) goes through the same Grace partitioning: 64 build partitions of about 10 MB.
- Disk needed: at most about 1.3 times the input in runs (judgement). I/O is sequential.
- The 256 MiB cage holds because no structure's size depends on the data size, only on `B`.

## 7. Leases, epochs and fencing (zero master, CP)

### 7.1 Model

- **Voters:** StatefulSet ordinals 0, 1 and 2, or ordinal 0 alone when `replicas = 1`. Workers above ordinal 2 are clients. Membership is fixed at 3 voters for every replica count of the ladder, so HPA scaling never reconfigures the quorum. Voters write their state to a CRC-framed log on their own volume with `file_sync` before answering, so a restarted voter keeps its promises.
- **Per chunk, a voter keeps** `promised` (highest epoch promised), `accepted = (epoch, holder, ttl_ms)` together with the voter-local monotonic time it accepted, and `committed = (epoch, digest) | none`.
- **Time:** monotonic clocks only (`monotonic_ms`), lease length `TTL = 10 s`, renewal every 3 s, an assumed bound `rho = 0.01` on clock-rate drift, and a margin `delta = 500 ms`.

### 7.2 Messages (CSPK kinds 16 to 23; Caiman `enum LeaseMsg` with an exhaustive `match`)

| Kind | Message | Voter rule |
|---|---|---|
| 16/17 | `Prepare(chunk, e)` → `Promise(chunk, e, accepted, committed)` or `Nack(promised)` | promise if `e > promised` **and** (no accepted lease, or its voter-local age is at least `TTL x (1 + rho)`, or it is committed) |
| 18/19 | `Accept(chunk, e, holder, TTL)` → `Accepted` or `Nack` | accept if `e >= promised`; record the local receive time |
| 20 | `Renew(chunk, e)` | as `Accept` for the same `e` |
| 21/22 | `Commit(chunk, e, digest)` → `Committed` or `Nack` | accept if `e >= promised` and `committed` is none or equal |
| 23 | `Release(chunk, e)` | drop the lease at once (graceful drain) |

A client holds a lease after a majority of `Accepted`. It treats the lease as valid only until `t_send(Accept) + TTL x (1 - rho) - delta` on its own clock, and stops writing before that deadline (*self-fencing*). A chunk's output is visible only after a majority of `Committed`. Readers (the next stage, the sink) learn the committed epoch from a majority read and open only `<chunk>.<epoch>` files.

### 7.3 Safety and the N = 3 partition (2 against 1)

- **I1, one commit per chunk.** Committing epoch `e` needs a majority Q1. Any later epoch `e' > e` needs promises from a majority Q2. Two majorities of 3 share a voter, and that voter reports `committed = e` in its `Promise`, so the new holder learns the result and does not run the chunk again. This is single-decree Paxos with ballots equal to epochs.
- **I2, no split-brain output.** Files are named by (chunk, epoch) and read only through a committed record, so a fenced writer's files are never read. They are deleted by garbage collection.
- **I3, the minority halts.** The isolated side holds 1 voter at most, never a majority. It cannot acquire, renew or commit. Its holder's validity window ends before any voter's countdown can end, because the voter's countdown starts later (on receive) and runs longer (`1 + rho` against `1 - rho`). So the holder stops before anyone else can take the chunk. That is the CP choice: the minority becomes unavailable, it does not diverge.
- **I4, the majority makes progress.** After `TTL x (1 + rho)` on the voters, the majority side prepares `e + 1`, re-leases the isolated worker's chunks and finishes. Exactly-once follows from I1 plus "the job is done when every chunk has a commit record".
- **Test** (`bench/etl_1brc/cap_partition_sim.py`, B-2373): first under the deterministic simulator (`--seed`, D-B), then in Colima with `docker network disconnect` on one voter pod mid-run. Expected: on the minority, 0 commits after the cut and its fenced epoch visible in its log; on the majority, completion with output SHA-256 equal to the single-pass oracle; 0 lost rows, 0 duplicated rows.

### 7.4 Stop and kill

- **Graceful (HPA scale-down).** The program cannot see SIGTERM (A12), so the drain uses Kubernetes' `preStop` hook, which runs before SIGTERM: `httpGet /drain` on the worker's metrics port. The worker stops acquiring, finishes or aborts its current chunk, sends `Release` and answers. `terminationGracePeriodSeconds: 30`. A program-level signal channel would be simpler and is a follow-up item, not a prerequisite.
- **`SIGKILL -9` on 50% of the pods.** Their leases lapse after `TTL x (1 + rho)`, their chunks are re-leased at `e + 1`, and their temporary files are never read (I2). Killing 2 of the 3 voters stalls new leases until Kubernetes restarts them. This is unavailability by design, never a wrong answer, and the report counts it (`voter_stall_ms`).

### 7.5 Metrics for HPA (`std/cspark/metrics.cm` over `std/obs.cm`)

| Name | Kind | Meaning |
|---|---|---|
| `caiman_etl_pending_chunks` | gauge | chunks with no commit and no live lease, as seen by this worker's last majority read |
| `caiman_etl_lag_bytes` | gauge | input bytes of chunks with no commit |
| `caiman_etl_committed_chunks_total` | counter | commits this worker made |
| `caiman_etl_spill_bytes_total` | counter | bytes written to runs |
| `caiman_etl_fenced_total` | counter | leases this worker gave up by self-fencing |

`obs` has no labels (A8), so every name is per pod and the Prometheus Adapter aggregates over pods. The `/metrics` and `/drain` routes are a small handler over `std/http.cm` and `std/httpnet.cm` in `std/cspark/metrics.cm`, because std has no metrics helper. HPA: `minReplicas 1`, `maxReplicas 10`, target `caiman_etl_pending_chunks` average 4 per pod, scale-down stabilization 60 s. Manifests: `bench/etl_1brc/k8s/deployment.yaml` and `bench/etl_1brc/k8s/hpa-prometheus.yaml` (B-2373). The first holds a StatefulSet rather than a Deployment, because the voters need stable ordinals; the file keeps the name the item uses.

## 8. Object store reads over HTTPS Range

- **Missing today (A10):** DNS resolution and an HTTPS request helper. Both are prerequisites, to be filed as follow-up items; neither is designed here. Until they exist, the connector runs against (a) a loopback fixture server that serves `Range: bytes=a-b` with `206 Partial Content` over plaintext TCP (the default for CI and offline gates), or (b) an operator-provided dotted-quad address of a TLS-terminating proxy.
- **Reader:** one `HttpRange` source is split into `chunk_bytes` ranges. Each chunk issues `GET target` with `Range: bytes=s-e` and uses the record-boundary rule of section 5, reading one more range past `e` when its last record is cut. A response other than `206` with a matching `Content-Range` is an error for that chunk (retried under the same lease, then released). Nothing reads beyond the object's declared size.
- **Public datasets** (no private data; check each license before use; URLs and layouts are (unverified) until the connector is built): ClickBench `hits` in its TSV or CSV form, and NOAA GHCN-Daily yearly CSV files from the AWS Open Data registry. No gate depends on network access: every gate uses the fixture with recorded SHA-256 digests.

## 9. The ladder and the methodology (B-2373)

### 9.1 Cells (one cell at a time on the shared Mac, under `tools/host_lease.py --resource vm`; total RAM of a cell at most 20 GiB)

| Memory per pod | 1 | 3 | 5 | 10 |
|---|---|---|---|---|
| 256 MiB | 0.25 GiB | 0.75 | 1.25 | 2.5 |
| 512 MiB | 0.5 | 1.5 | 2.5 | 5 |
| 1 GiB | 1 | 3 | 5 | 10 |
| 2 GiB | 2 | 6 | 10 | 20 |
| 4 GiB | 4 | 12 | 20 | not run |

### 9.2 Workloads (generated deterministically by `bench/etl_1brc/gen_dataset.py`; at most 10 GB on disk; every expected answer is a recorded SHA-256)

- **W1:** 1BRC-shaped, 100 million to 1 billion rows `station;temperature` with seeded station names and a seeded distribution. Our own generator; no third-party data.
- **W2:** skewed and dirty CSV/NDJSON (NYC-Taxi-shaped skew, malformed rows), with the expected dead-letter count and digest.
- **W3:** TPC-H-*shaped* SF1, SF3 and SF10 `lineitem` and `orders` from our own generator (the official `dbgen` has its own licence terms, so it is not vendored), running the two-stage join and rollup of section 6.4.

### 9.3 1BRC: raw Caiman against `std/cspark`

- (a) **Raw:** one hand-written binary: byte scan, `hk_upsert_slice` on the station name, and four accumulators.
- (b) **Framework, local:** the plan `Scan(CSV) → HashAggregate(station; MIN, MAX, SUM, COUNT) → Sink`, one replica.
- (c) **Framework, distributed:** the same plan with `PARTIAL → ExchangeShuffle → FINAL` at 3, 5 and 10 replicas.
- **Framework overhead** = `(instructions(b) - instructions(a)) / instructions(a)` on the Mac (instructions are the primary measure there), with wall time and peak RSS reported beside it.

**Pre-registered:** overhead at most 15% (credence 0.7). **Reversal trigger:** above 25% reopens the operator design (vectorized bytecode, the selection-vector cost) before any distributed run is reported.

### 9.4 Recorded per run (DECISIONS 73.1 provenance in full)

Compiler commit, plan digest, binary hash, flags, image ids, host, cell, wall time, CPU instructions, peak RSS, `peak_live_bytes`, spill bytes, OOM kills (expected 0), lease epochs issued, fenced leases, voter stall time, output SHA-256, lost and duplicated rows (expected 0 and 0).

### 9.5 Predictions (judgement credences, 80% intervals; registered in `bench/etl_1brc/predictions.json` before the first run)

| Claim | Prediction |
|---|---|
| OOM kills over all 19 cells | 0 (credence 0.85) |
| Output SHA-256 equal to the oracle in every cell, after every chaos event | yes (0.9) |
| W1 at 1B rows, 1 x 2 GiB, raw Caiman, Mac | 9-25 s wall (0.6; disk-cache-warm) |
| W3 SF10 in 1 x 256 MiB finishes (40:1) | yes (0.75), 2-8 x the 1 x 4 GiB wall time |
| Scaling W1 from 1 to 10 x 1 GiB | 5-8 x faster in wall time (0.6), bounded by the Colima VM's cores |
| N=3 partition: minority commits after the cut | 0 (0.95) |

## 10. Files and order (one wave after the dependencies)

`std/cspark/caiman.toml`, `plan_proto.cm` (codec, node table, `PlanError`), `column_batch.cm` (slab layout), `expr.cm` (bytecode), `ops.cm`, `shuffle_spill.cm` (exchange and the spill state machine), `lease.cm` (voter and client), `s3_range_reader.cm` (fixture-first), `metrics.cm`; `examples/cspark_1brc/`; and the B-2373 harness under `bench/etl_1brc/`. The module names keep those of the item's first spec revision where one exists.

Order:

1. `column_batch.cm` and `plan_proto.cm`, tested on both engines.
2. Single-node `ops.cm` with spill (S3 of the vision), checked against the W1 and W3 oracles.
3. `lease.cm` under the simulator.
4. Distributed exchange.
5. Kubernetes and the ladder.

Gates are run by the implementing sessions through `tools/host_lease.py`, never by this session.

Dependencies:

- B-2392: `hk_` v2, CH64, `hash_partition`.
- B-1013: `FLOAT64`.
- B-2350 and B-2351: transport v1.
- Two follow-ups to file: DNS plus an HTTPS helper, and a program-visible SIGTERM.
- T0-08 (P4): x86_64 claims.

## 11. Owner decisions

- **O3:** big-endian values in batch v0 (recommended), with the reversal trigger of section 4.1.
- **O4:** the lease store. (A) quorum among 3 voter workers (recommended: self-contained, testable in the simulator and in Colima with no API server); (B) Kubernetes `Lease` objects (etcd does the consensus, but a test needs a cluster, and the CAP test then partitions a worker from the API server rather than from peers).
- **O5:** transport v0 as CSPK frames now (recommended), against waiting for std/grpc.

## 12. Out of scope

Parquet, SQL text parsing, outer and non-equi joins, Python UDFs (D-A runs them in a separate worker over Arrow IPC; later), power-loss durability (A7), dynamic voter membership, and any change to the compiler or runtime.
