# std/cqrs and std/cqrs_pg: Pure DDD/CQRS, CMSNAP01 Snapshots, Idempotent Sagas, and Fenced Postgres Outbox

Status: current
Area: spec
Covers: std/cqrs/caiman.toml, std/cqrs/core.cm, std/cqrs/projector.cm, std/cqrs/snapshot.cm, std/cqrs/saga.cm, std/cqrs/sim.cm, std/cqrs_pg/caiman.toml, std/cqrs_pg/migrations.sql, std/cqrs_pg/pg_store.cm, std/cqrs_pg/outbox.cm, tools/ci/run_external_ledger_cqrs.sh, prototype/tests/ledger_cqrs_smoke.rs

One-line child sentence: `std/cqrs` provides pure layer-2 DDD aggregates, static `Registry` projectors and upcasters, `CMSNAP01` aggregate snapshots, compile-time `idempotent fn` Sagas, and a 10,000-seed deterministic simulator, while `std/cqrs_pg` pairs them with fenced PostgreSQL event storage and transactional outbox relay at layer 4.

Design reference: `docs/design/DDD_CQRS_EVENT_SOURCING_ARCHITECTURE_SPEC.md`. Both packages add zero new compiler surface (`+0` keywords, `+0` error codes, `+0` runtime builtins).

## 1. Package Layering (`E1504`) and Disjoint Dependencies

| Package | Layer | `depends` | `shared` | Foreign C Libs | Purpose |
|---|---|---|---|---|---|
| `std/cqrs` | `2` | `["std"]` | `["std"]` | none | Pure domain/CQRS contracts, projectors, upcasters, `CMSNAP01` snapshots, idempotent Sagas, deterministic simulator (`--engine both`). |
| `std/cqrs_pg` | `4` | `["std", "decimal", "postgres", "cqrs"]` | `["std", "decimal", "postgres", "cqrs"]` | transitive (`postgres`) | Fenced PostgreSQL event store (`caiman_events`), transactional outbox (`caiman_outbox`), projection checkpoints (`caiman_proj_ckpt`), `broker/s1` relay. |

Keeping `std/cqrs` at `layer = 2` with zero dependency on `std/postgres` (`layer = 3`, pulling `[foreign.Crypto]` and `[foreign.Tls]`) guarantees pure domain and application packages compile and run cleanly on both the interpreter and C with zero FFI bindings.

## 2. `std/cqrs` Module Reference (`layer = 2`)

Manifest `std/cqrs/caiman.toml`: `package = "cqrs"`, `layer = 2`, `depends = ["std"]`, `shared = ["std"]`, `exposes = ["*"]`, `opaque = ["StreamVersion"]`, `[limits] max_exposed = 200`.

### 2.1 `core.cm`: Domain Types, POD Batches, and Reference Aggregate

- **Opaque version token (`E0706` outside `cqrs`):** `StreamVersion`, constructed only via `stream_version_new(ver: Int): Result[CqrsErr, StreamVersion]` (rejects `ver < 0`), read via `stream_version_get(v)`, and incremented via `stream_version_next(v)`.
- **Error model:** `CqrsErr { StaleEpoch, VersionConflict, BadFrame, CorruptSnapshot, ConfigMismatch, InvalidCommand, UpcastFailed, SagaFailed }` (`impl Error`, `code: "E_CQRS"`). Cross-package `match` arms end with `_` (`E0506`).
- **Strict POD event discipline (`E0111`):** `PodEventRec { version, event_type, schema_ver, fencing_epoch, arg0, arg1, arg2, arg3 }` contains only `Int` fields so `Vec[PodEventRec]` satisfies `pod_in`. `EventEnvelope` adds `stream_id: Str` for borrowed single-event projection and upcasting (`pod_rec_to_envelope(stream_id: borrow Str, rec: PodEventRec): EventEnvelope`). PII (`Classified[Str]`) and arbitrary text stay out of `Vec[Ev]`, linked by integer `audit_seq`.
- **Zero-`Vec` framed event batches (`var Bytes`):** 64-byte big-endian POD frames (`8 x i64`) manipulated in reusable caller-owned buffers via `cqrs_batch_reset`, `cqrs_batch_push`, `cqrs_batch_count`, and `cqrs_batch_read_at`.
- **Reference aggregate (`LedgerAccount`):** `LedgerCmd` (`OpenAccount`, `Deposit`, `PlaceHold`, `CaptureHold`, `ReleaseHold`, `TransferOut`), `LedgerEvent` (`AccountOpened`, `Deposited`, `HoldPlaced`, `HoldCaptured`, `HoldReleased`, `TransferredOut`), `ledger_account_init`, `ledger_decide` (pure validation, returns `Err(CqrsErr::StaleEpoch)` when `epoch < state.active_epoch`), `ledger_evolve` (in-place `var LedgerAccount` mutation, `0` heap allocs), `ledger_event_to_pod`, and `ledger_decide_into` (writes directly to a caller-owned `var Bytes` batch).

### 2.2 `projector.cm`: Static `Registry` Projectors and Sequential Upcasters

- **Read model & errors:** `ReadModel { total_posted_minor, total_held_minor, account_count, last_offset }`, `read_model_init()`, `ProjErr { CorruptPayload, StorageFailed, Fenced }`, `UpcastErr { UnsupportedVersion, CorruptEvent }`.
- **Static projector dispatch (`R-TRT-11`):** `CQRS_STD_PROJECTORS: Registry[Int, fn(ReadModel, borrow EventEnvelope): Result[ProjErr, ReadModel]]` routes event types `1..6` through a compile-time integer switch with `+0` compiler changes (pure value fold, no `var` in `Registry` signatures). `cqrs_project_step` skips unknown event types cleanly; `cqrs_project_vec` folds `Vec[PodEventRec]`.
- **Static sequential upcasting:** `CQRS_STD_UPCASTERS: Registry[Int, fn(borrow EventEnvelope): Result[UpcastErr, EventEnvelope]]` keys handlers by `event_type * 1000 + schema_ver` (`1001`, `2001`, `3001`, `4001`, `5001`, `6001` for `v1 -> v2`). `cqrs_upcast_to(ev, target_schema_ver)` loops `while cur.schema_ver < target_schema_ver`, backfilling `fencing_epoch` and rejecting missing/downward versions with `Err(UpcastErr::UnsupportedVersion)`.

### 2.3 `snapshot.cm`: `CMSNAP01` Aggregate Snapshots and Tail Replay

- **48-byte account state codec:** `cqrs_account_encode_state(state, out)` packs `LedgerAccount` into six big-endian 8-byte words (`active_epoch`, `version`, `posted_minor`, `held_minor`, `account_id`, `(opened << 32) | ccy`); `cqrs_account_decode_state(buf, off)` validates bounds and balance invariants (`0 <= held_minor <= posted_minor`), returning `Err(CqrsErr::CorruptSnapshot)` on malformed bytes.
- **`CMSNAP01` framing (`std/streamstore.cm`):** `cqrs_snap_encode(frame_out, state_bytes, partition, gen, resume, cfg_digest, rule_digest)` computes `input_chk = crc32c(state_bytes)` and calls `ss_snap_encode`, producing the exact 136-byte Castagnoli CRC-32C frame for 48-byte state payloads (`frc_crc = 0x59de25b6`, `input_chk = 0x2c878b53` on the reference vector).
- **Zero-panic checked restore:** `cqrs_snap_load_into(frame, cfg_digest, rule_digest, dst)` decodes via `ss_snap_decode`, validates `cfg_digest` and `rule_digest` (`Err(CqrsErr::ConfigMismatch)` on mismatch), loads into caller pre-sized `dst` (`bytes_with_cap`) via `ss_snap_load` (`Err(CqrsErr::BadFrame)` with `0` panics when `dst` capacity is undersized), and re-verifies `crc32c(dst) == input_chk`. `cqrs_snap_load_or_cold` returns `resume` on valid snapshots or `0` on empty/corrupt/mismatched frames.
- **Tail replay:** `cqrs_replay_tail(state, stream_id, evs, resume_ver, target_schema_ver)` upcasts via `cqrs_upcast_to` and applies strictly events with `ev.version > resume_ver`.

### 2.4 `saga.cm`: Compile-Time `idempotent fn` Sagas (`R-SND-8` / `E0408`)

- **Monotone lattice:** `SAGA_PENDING(0) < SAGA_HELD(1) < SAGA_SETTLING(2) < { SAGA_SETTLED(3) | SAGA_DECLINED(4) | SAGA_VOIDED(5) } < SAGA_REFUNDED(6)`.
- **Pure idempotent transitions:** `pub idempotent fn saga_advance(cur_state, outcome_code, idem_key, now_ms): Result[SagaErr, SagaPlan]` is compiler-checked under `R-SND-8` (`E0408` forbids `Clock`, `Rand`, network, disk, and channel builtins). Duplicate outcomes and stale lower outcomes return `SagaStep::Noop` (`has_action = false`); out-of-order `SAGA_REFUNDED` arriving while `SAGA_HELD`/`SAGA_SETTLING` advances to `SAGA_REFUNDED` with `SagaStep::ReleaseSource` so any late `SAGA_SETTLED` is absorbed as `Noop`; terminal decline/void triggers `ReleaseSource`.
- **Deterministic LIFO compensation:** `pub idempotent fn saga_compensate(failed_step_idx, saga_id, attempt, now_ms): Result[SagaErr, Vec[SagaPlan]]` emits reverse-order compensation actions (`failed_step_idx - 1 .. 0`) with deterministic `idem_key = saga_id * 1000 + 900 + idx` independent of retry `attempt`, returning `Err(SagaErr::CompensationExhausted)` once `attempt >= 8`.
- **Explicit retry loop:** `saga_run_with_retries` retries `TransientTransport` without requiring 0-argument `retry(f)` (`E1403`).

### 2.5 `sim.cm`: 10,000-Seed Deterministic Simulator

`cqrs_sim_run_range(seed_start, seed_count): CqrsSimReport` executes pure deterministic simulation (`0` `Clock`, `0` `Rand`, `0` I/O) verifying across every seed: double-entry balance conservation across currencies (`840`, `978`, `392`), zombie stale-epoch fencing (`Err(StaleEpoch)`), projector `ReadModel` agreement, duplicate `idem_key` absorption, out-of-order `Refunded`-before-`Settled` webhooks, terminal LIFO compensation, `v1 -> v2` upcast equivalence, and random `CMSNAP01` snapshot-cut tail-replay equivalence.

## 3. `std/cqrs_pg` Overview (`layer = 4`)

`std/cqrs_pg` integrates `std/cqrs` with `std/postgres` (`pg_fenced_tx`) and `broker/s1` without two-phase commit:

- `migrations.sql`: defines `caiman_events(stream_id, version, event_type, schema_ver, payload, fencing_epoch)` with `PRIMARY KEY (stream_id, version)`, `caiman_outbox(seq, topic, partition_key, event_type, schema_ver, payload, producer_id, producer_epoch, published)`, and `caiman_proj_ckpt(projector_id, partition_id, last_offset, fencing_epoch)` with `PRIMARY KEY (projector_id, partition_id)`.
- `pg_store.cm`: loads stream tails (`version > resume`), appends events + outbox rows atomically inside one `pg_fenced_tx` (`caiman_fence` epoch check + `caiman_idem` deduplication), and updates `caiman_proj_ckpt` monotonically.
- `outbox.cm`: polls unpublished `caiman_outbox` rows, produces batches to `broker/s1` with deterministic `(producerId, producerEpoch, baseSequence)`, and marks `published = TRUE` only after quorum acknowledgement.

## 4. External 5-Layer Hexagonal Usage via `CAIMAN_STD_ROOT`

Enterprise applications consume `std/cqrs`, `std/decimal`, `std/postgres`, and `std/cqrs_pg` out-of-tree via `CAIMAN_STD_ROOT` (`0` symlinks, keeping `loader.rs` canonicalization and Windows Tier-2 builds portable):

- **Layer 3 (`<ctx>_domain`):** `depends = ["std", "decimal"]` — pure aggregates (`opaque`, `aggregates` enforced by `E0706`), commands, POD events, `0` FFI.
- **Layer 4 (`<ctx>_ports`):** `depends = ["std", "decimal", "<ctx>_domain"]` — port traits and DTOs, `0` FFI.
- **Layer 5 (`<ctx>_application`):** `depends = ["std", "decimal", "<ctx>_domain", "<ctx>_ports", "cqrs"]` — command handlers, Saga orchestration, projectors, `0` FFI.
- **Layer 6 (`<ctx>_adapters`):** `depends = [..., "postgres", "cqrs_pg"]` — PostgreSQL event store, outbox relay, `Classified[Str]` audit sink.
- **Layer 7 (`<ctx>_app`):** composition root, HTTP ingress, `SIGTERM` drain.

CI validates the external reference repository via `tools/ci/run_external_ledger_cqrs.sh`, while `prototype/tests/ledger_cqrs_smoke.rs` provides an offline seam test inside the local gates.

## 5. Verification

- `caiman-proto --lint-report --lint-deny std/cqrs/core.cm std/cqrs/projector.cm std/cqrs/snapshot.cm std/cqrs/saga.cm std/cqrs/sim.cm`
- `cargo test --test cqrs_pkg` (manifest/lint/zero-`// core:` checks, dual-engine core/projector/upcaster/batch tests, 136-byte `CMSNAP01` CRC-32C vector & corruption/undersized/tail-replay checks, 10,000-seed simulation & interp/MIR/C parity, negative compile-fail pins for `E0706`/`E0111`/`E1504`/`E1502`/`E0408`, and `std/postgres/numeric.cm` OID 1700 + JSON + Python `decimal.Decimal` randomized roundtrip under `-O2` and ASan+UBSan+LSan).
