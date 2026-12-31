# std/cspark: Pure-Caiman Vectorized Query Engine and Distributed Protocol (B-2391)

Status: current
Area: stdlib
Covers: std/cspark/, examples/cspark_1brc/, prototype/tests/std/cspark_2391_plan_codec.cm, prototype/tests/std/cspark_2391_spill.cm, prototype/tests/std/cspark_2391_lease_sim.cm

`std/cspark` implements **a Spark-class engine for a subset** (`docs/design/DATA_INFRA_VISION.md:97`) in pure Caiman with no JVM in the process (`docs/design/CSPARK_PROTOCOL_AND_ENGINE_SPEC.md`). It covers the declared 7-operator DAG subset (`Scan`, `Filter`, `Project`, `HashAggregate`, `HashJoin`, `ExchangeShuffle`, `Sink`) over 7 column types (`INT64`, `BOOL`, `UTF8`, `DATE32`, `TIMESTAMP_MS`, `DECIMAL64`, `FLOAT64`), backed by Arrow-shaped `CMCB0001` slabs, radix-hash-partitioned `CMSNAP01` spill, `CSPK` wire framing, epoch-fenced 3-voter leases, HTTP `206 Partial Content` Range scanning, and Prometheus `/metrics` + `/drain` serving. Plans outside the subset are rejected deterministically with typed `PlanError`.

Speed comparisons follow DECISIONS 62.3 and 73.1 (`C via gcc -O2` / `C via clang -O2`, paired provenance). Nothing here claims `"a Spark replacement"` or `"faster than Rust"`.

## 1. Package Layout and Limits

Manifest (`std/cspark/caiman.toml`):
- `package = "cspark"`, `layer = 2`, `depends = ["std"]`, `shared = ["std"]`, `exposes = ["*"]`
- `[limits]`: `max_exposed = 280`, `max_fn_lines = 60`, `max_nesting = 4`, `max_params = 6`, `max_file_lines = 500` (matching `std/mlnn/caiman.toml`, with `max_exposed` raised from `200` for split internal modules).
- Per `tools/core_map.py`, nested `std/cspark/*.cm` omits `// core:` annotations and leaves `std/caiman.toml` and `CORE_MAP.json` untouched.

Modules:
- `plan_proto.cm`: `PlanProto v0` protobuf codec, topological DAG validator (`0` closure shipping; `Call.function_id` `1..17` std or `>= 1000` static `Registry`), `PlanError`, and `CSPK` frame codec.
- `column_batch.cm`: `CMCB0001` 64-byte aligned columnar slab, `cb_new`, `cb_clear`, `cb_pack`, and column readers/writers.
- `expr.cm`: vectorized expression bytecode evaluator (`expr_eval_filter`, `expr_eval_into_col`).
- `shuffle_spill.cm`: radix-hash-partitioned out-of-core spill (`CMSNAP01` + `CRC-32C` via `std.streamstore`) across levels `0..3`.
- `lease.cm`: 3-voter epoch-fenced quorum (`LeaseMsg` kinds `16..23`, `TTL = 10s`, `rho = 0.01`, `delta = 500ms`), durable voter state (`CRC-32C` + `file_sync`), and deterministic `N=3` partition simulator (`lease_sim_partition`).
- `lease_rpc.cm`: live TCP `CSPK` `LeaseMsg` voter responder (`lease_voter_serve_port`) and 2-of-3 quorum client (`lease_probe_chunk`, `lease_chunk_epoch`, `lease_acquire_chunk`, `lease_commit_chunk`, `lease_release_chunk`) with client self-fencing before `TTL*(1-rho)-delta`.
- `s3_range_reader.cm`: fixture-first HTTP `206 Partial Content` `Range: bytes=s-e` reader over `std.http` + `std.httpnet`, bounded retries, and newline record splitting.
- `metrics.cm`: `std.obs` metric registry (`caiman_etl_pending_chunks`, `caiman_etl_lag_bytes`, `caiman_etl_committed_chunks_total`, `caiman_etl_spill_bytes_total`, `caiman_etl_fenced_total`) and `/metrics`, `/health`, `/drain` HTTP server.
- `ops_csv.cm`: row-buffered streaming CSV scanner (`csp_csv_scan_file`) and general/range CSV aggregate fallback (`csp_agg_csv_full`, `csp_agg_csv_range_full_to_spill`).
- `ops_agg.cm`: `HashAggregate` accumulator/spill state, spill-partition merging, and distributed chunk partial spill/merge (`csp_agg_write_chunk_spill`, `csp_agg_merge_chunk_paths`).
- `ops_agg_fast.cm`: zero-copy streaming fast path (`csp_agg_csv_entry`, `csp_agg_csv_range_to_spill`) for unquoted delimited `Scan(CSV) -> Aggregate` plans with slice-direct `hk_upsert_slice`, falling back to `ops_agg.cm` on quotes or unsupported schemas.
- `ops.cm`: vectorized operator execution (`cspark_run_local`, `cspark_run_worker`, `CsparkRunStats`) including partitioned out-of-core `HashAggregate` spill, Grace hash-partition join fallback (`skew_fallbacks`), and multi-replica TCP `CSPK` chunk coordination.
- `shuffle_spill.cm`, `ops_agg.cm`, `ops_agg_fast.cm`, and `ops.cm` call `B-2392` `std.data` + builtins (`bytes_hash64`, `hash_partition`, `hk_clear`, `hk_find_slice`, `hk_upsert_slice`) directly (the temporary `w1_shim.cm` was removed at integration).

## 2. Protocol & Architecture Decisions (`O3`–`O5`)

- **O3 (ColumnBatch v0 byte order + reversal trigger):** `CMCB0001` keeps Arrow buffer order, 64-byte alignment, LSB-first validity bitmaps, and `UTF8` `(rows + 1) x 4`-byte offset tables, using big-endian scalar values (`flags` bit 0 = `1`) via `bytes_get_be`/`bytes_put_be`/`bytes_get_i64` in v0. **Reversal trigger (`docs/design/CSPARK_PROTOCOL_AND_ENGINE_SPEC.md` §4.1):** if native constant-width little-endian builtins (`bytes_get_le`/`bytes_put_le`) land, increment `schema_version` (`v1`) to store little-endian Arrow values and clear bit 0.
- **O4 (3-voter quorum leases):** 3 voter workers maintain persistent `(chunk, epoch, promised, accepted, lease_ttl_ms, lease_start_ms, committed)` tables (`72` bytes/chunk) synced with `CRC-32C` + `file_sync`. Voters evaluate expiry on local monotonic clocks `(ttl_ms * 101 + 99) / 100`. Clients self-fence strictly before `t_send + (ttl_ms * 99) / 100 - 500` (`delta = 500ms`), guaranteeing `0` minority commits after an asymmetric `N=3` (2-vs-1) partition.
- **O5 (CSPK framing):** v0 frames wrap proto3 bodies as `u32 length | u32 crc32c(kind..end) | u16 kind | u16 version(0) | body` (big-endian, max 16 MiB). Kinds: `1..5` (`SubmitPlan`..`JobDone`) and `16..23` (`LeasePrepare`..`LeaseRelease`).

## 3. Public API Reference

### `std.cspark.plan_proto`
- Types: `ColType`, `Field`, `FieldSpec`, `Schema`, `PlanBudget`, `HttpRangeSpec`, `HttpRangeRef`, `SourceKind`, `DataFormat`, `CsvOptions`, `AggFn`, `AggPhase`, `AggSpec`, `JoinType`, `SinkTarget`, `ExprLit`, `ExprOp`, `ScanNode`, `FilterNode`, `ProjectNode`, `AggNode`, `JoinNode`, `ExchangeNode`, `SinkNode`, `Node`, `CsparkPlan`, `PlanError`, `CsparkFrame`.
- Functions: `csp_schema_new(ver: Int): Schema`, `csp_schema_add(s: var Schema, name: Str, ct: ColType, nullable: Bool, scale: Int)`, `csp_schema_len(s: borrow Schema): Int`, `csp_schema_field(s: borrow Schema, i: Int): Field`, `csp_plan_str(p: var CsparkPlan, s: Str): Int`, `csp_plan_new(digest: Bytes, budget: PlanBudget, deadline_ms: Int): CsparkPlan`, `csp_frame_encode(kind: Int, ver: Int, body: borrow Bytes, w: var Bytes)`, `csp_frame_decode(b: borrow Bytes, off: Int): Result[PlanError, CsparkFrame]`, `csp_plan_encode(p: borrow CsparkPlan, w: var Bytes)`, `csp_plan_decode(b: borrow Bytes): Result[PlanError, CsparkPlan]`, `csp_plan_validate(p: borrow CsparkPlan): Result[PlanError, Int]`, `csp_plan_node_schema(p: borrow CsparkPlan, idx: Int): Schema`.

### `std.cspark.column_batch`
- `cb_magic(): Int`, `cb_rows(b: borrow Bytes): Int`, `cb_cols(b: borrow Bytes): Int`, `cb_flags(b: borrow Bytes): Int`, `cb_col_type(b: borrow Bytes, col: Int): Int`, `cb_validity_off(b: borrow Bytes, col: Int): Int`, `cb_offsets_off(b: borrow Bytes, col: Int): Int`, `cb_values_off(b: borrow Bytes, col: Int): Int`, `cb_valid_magic(b: borrow Bytes): Bool`, `cb_new(schema: borrow Schema, max_rows: Int): Bytes`, `cb_clear(b: var Bytes)`, `cb_is_null(b: borrow Bytes, col: Int, row: Int): Bool`, `cb_set_null(b: var Bytes, col: Int, row: Int, is_null: Bool)`, `cb_get_i64` / `cb_set_i64`, `cb_get_f64` / `cb_set_f64`, `cb_get_date32` / `cb_set_date32`, `cb_get_bool` / `cb_set_bool`, `cb_utf8_off`, `cb_utf8_len`, `cb_push_utf8`, `cb_set_rows(b: var Bytes, rows: Int)`, `cb_pack(src: borrow Bytes, dst: var Bytes): Bool`.

### `std.cspark.expr`
- `expr_eval_filter(p: borrow CsparkPlan, pred_root: Int, batch: borrow Bytes, sel: var Vec[Int]): Result[PlanError, Int]`
- `expr_eval_into_col(p: borrow CsparkPlan, expr_root: Int, batch: borrow Bytes, out_batch: var Bytes, out_col: Int): Result[PlanError, Int]`

### `std.cspark.shuffle_spill`
- Types: `SpillRunId`, `PartitionSet`.
- Functions: `spill_run_path`, `spill_partition_key`, `spill_partition_int`, `spill_encode_run`, `spill_decode_run`, `spill_write_run`, `spill_read_run`, `spill_copy_row`, `spill_repartition_batch`.

### `std.cspark.lease`
- Types: `LeasePrepare`, `LeasePromise`, `LeaseAccept`, `LeaseAccepted`, `LeaseRenew`, `LeaseCommit`, `LeaseCommitted`, `LeaseRelease`, `LeaseMsg`, `LeaseSimResult`.
- Functions: `lease_msg_kind`, `lease_msg_encode`, `lease_msg_decode`, `lease_client_valid_until`, `lease_client_is_valid`, `lease_voter_new`, `lease_voter_step`, `lease_voter_persist`, `lease_voter_load`, `lease_sim_partition`.

### `std.cspark.s3_range_reader`
- Types: `ByteRange`, `ContentRange`.
- Functions: `s3_format_range_header`, `s3_parse_content_range`, `s3_split_chunks`, `s3_align_record_bounds`, `s3_fetch_range`.

### `std.cspark.metrics`
- `cspark_metrics_new(): Bytes`, `cspark_metrics_set_pending`, `cspark_metrics_set_lag`, `cspark_metrics_inc_committed`, `cspark_metrics_inc_spill`, `cspark_metrics_inc_fenced`, `cspark_metrics_render`, `cspark_serve_http_live`, `cspark_serve_http`.

### `std.cspark.ops`
- `CsparkRunStats` (`rows_in`, `rows_out`, `spill_bytes`, `fenced_count`, `skew_fallbacks`).
- `cspark_run_local(plan: borrow CsparkPlan): Result[PlanError, CsparkRunStats] with Disk, Clock`.
- `cspark_run_worker(plan: borrow CsparkPlan, worker_id: Int, num_workers: Int, voter_addrs: borrow Bytes, data_port: Int, metrics_port: Int): Result[PlanError, CsparkRunStats] with Net, Disk, Clock, Suspend, Spawn`.
