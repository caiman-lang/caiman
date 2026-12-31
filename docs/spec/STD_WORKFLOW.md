# std/workflow: effect-checked durable execution engine, binary journal, timer wheel, sagas, and actor mesh integration

Status: current
Area: spec
Covers: std/workflow/caiman.toml, std/workflow/sha256_pure.cm, std/workflow/core.cm, std/workflow/journal.cm, std/workflow/schema.cm, std/workflow/timer_wheel.cm, std/workflow/saga.cm, std/workflow/engine.cm, std/workflow/pg_bridge.cm, std/workflow/chaos_sim.cm, std/workflow/workflow.cm

**Date:** 2026-12-29. **Supersedes:** none. **Companion design & proof:** [DURABLE_WORKFLOWS_AND_RESILIENCE_SPEC.md](../design/DURABLE_WORKFLOWS_AND_RESILIENCE_SPEC.md), [DURABLE_WORKFLOW_DETERMINISM_AND_CHAOS_PROOF.md](../reviews/DURABLE_WORKFLOW_DETERMINISM_AND_CHAOS_PROOF.md).

**One-line child sentence:** `std/workflow` remembers every step a long-running job takes in a safe log so a crashed server can pick up right where it stopped without repeating finished work or running forever on a broken undo step.

---

## 1. Architecture & Complexity Budget

`std/workflow` is a Layer 4 standard library package (`package = "workflow"`, `layer = 4`, `depends`/`shared = ["std", "resilience", "actor_mesh", "lease", "postgres"]`, `opaque = ["IdempotencyKey", "IdempotentWitness", "WfJournalHandle"]`) delivering Temporal/Restate-class durable execution inside Caiman with:

- **Zero** external orchestration daemon, **zero** JVM, and **zero** tracing GC;
- **+0** reserved keywords, **+0** contextual words, **+0** grammar productions, **+0** error codes, **+0** warning codes, and **+0** restricted `__` intrinsics;
- **Zero** weakening of guarantees `G1–G8` (`docs/design/ARCHITECTURE.md` §4).

### Compile-Time Determinism & Privacy Guarantees

1. **Pure Orchestration (`G3`, `E0301`):** `pub fn decide_step(state: borrow WfState, ev: WfEvent): WfDecision` has an empty effect row `[]`. Any transitive call to `Clock`, `Rand`, `Net`, `Disk`, `Spawn`, `Suspend`, or `Foreign[X]` fails compilation with `E0301`. Logical timestamps, seeds, signals, and activity results enter `decide_step` strictly through journaled `WfEvent` values.
2. **Two-Layer Idempotence (`G5`/`G6`, `E0408` + `E0706`):** `wf_derive_idem_key`, `wf_derive_comp_idem_key`, `wf_idem_bytes`, `wf_idem_hex`, `wf_mint_witness`, and `wf_build_cmd_frame` are `idempotent pub fn` (`E0408` forbids clocks, RNG, and non-idempotent callees). `IdempotencyKey` and `IdempotentWitness` are `opaque` (`E0706` prevents external construction or forgery).
3. **Exhaustive Dispatch (`G5`, `E1407`):** `WfEvent` and `WfDecision` are `unique enum` types compiled to zero-boxing tag switches.
4. **Classified PII Hygiene (`G5`, `E0406` / `E1401`):** Sensitive workflow tags and signal payloads remain wrapped in `Classified[Str]`; accidental `print`/`log` fails with `E0406` and display goes through `wf_redact_pii` (`cls_mask_last`).

### Module Layout

| Module | Role |
|---|---|
| `std/workflow/sha256_pure.cm` | Pure-Caiman `idempotent fn wf_sha256` (32-byte digest, dual-engine bit-exact). |
| `std/workflow/core.cm` | `WfErr`, `ActivityErr`, `opaque` `IdempotencyKey`/`IdempotentWitness`, `WfState`, `WfEvent`, `WfDecision`, pure `decide_step`, `wf_http_status`. |
| `std/workflow/journal.cm` | `WFJ1` 52-byte big-endian record codec, `CMSNAP01` snapshot framing (`ss_snap_encode`/`ss_snap_decode`), wrap-safe Kafka `(producerId, producerEpoch)` mapping, `wf_kind_cfg_digest`. |
| `std/workflow/schema.cm` | `StateV1`/`StateV2`/`StateV3` codecs, closed-world `Registry` upcaster chain (`decode_versioned_state`, `wf_upcast_snapshot_and_tail`), fail-closed `SchemaGap`/`MalformedEvent`. |
| `std/workflow/timer_wheel.cm` | 4-level coarse hierarchical timer wheel (`1 s / 1 m / 1 h / 1 d`, 32-day span), zero idle wakeups, cross-reboot `tw_recover_remaining_ms` clamp. |
| `std/workflow/saga.cm` | LIFO `SagaStack` compensation engine, overflow-safe seeded exponential backoff, `max_attempts = 8` poison-pill quarantine with SHA-256 `CAIMAUD1` audit emission and verification. |
| `std/workflow/engine.cm` | Single-writer slot actor `WfEngine`, Kafka v2 `acks=all` 2-of-3 quorum & error `45`/`47` fencing, `WfFencedStore` (`pg_fenced_tx` twin), bounded 256-entry `Channel[MeshEnvelope]` mailbox, 4,096-entry SwissTable v2 dedup, child `CAMF` `Ask`/`Cancel`, `SIGTERM` drain, `wf_checkpoint`/`wf_recover`, and `P-W6` benchmark. |
| `std/workflow/pg_bridge.cm` | `wf_pg_fenced_exec` bridging `WfPgReq` + `IdempotencyKey`/`IdempotentWitness` to `std/postgres/fenced.cm` (`pg_fenced_tx`), mapping `PgError::Fenced` to `ActivityErr::Fenced`. |
| `std/workflow/chaos_sim.cm` | Deterministic 10-trace adversarial chaos suite (`wf_chaos_trace1`..`wf_chaos_trace10`, `wf_chaos_run_all_200`) verifying invariants `I1..I10`. |
| `std/workflow/workflow.cm` | Public package facade importing all dual-engine workflow modules. |

---

## 2. `WFJ1` Binary Journal & `CMSNAP01` Snapshot Formats

### `WFJ1` 52-Byte Header (`[0..52)`) + Payload (`[52..52 + payload_len)`)

| Offset | Width | Field | Constraints |
|---|---:|---|---|
| `[0..4)` | 4 B | `magic` | Big-endian `0x57464A31` (`1464224305`, `"WFJ1"`). |
| `[4..8)` | 4 B | `crc32c` | `crc32c(rec, 8, 44 + payload_len)`. Verified before decoding; mismatch fails stop (`WfErr::Corrupt`, `docs/design/FAILURE_MODEL.md` rule 10). |
| `[8..10)` | 2 B | `record_kind` | `1..13` (`Start`, `ActivityScheduled`, `ActivityCompleted`, `ActivityFailed`, `TimerArmed`, `TimerFired`, `SignalReceived`, `ChildSpawned`, `ChildCompleted`, `CompPushed`, `CompApplied`, `CompPoisonPill`, `Completed`). |
| `[10..12)` | 2 B | `schema_ver` | `>= 1`. |
| `[12..16)` | 4 B | `flags` | Must be `0` in v1. |
| `[16..32)` | 16 B | `workflow_id` | 128-bit workflow instance ID, verified on tail replay. |
| `[32..40)` | 8 B | `seq_no` | Strictly monotonic per `workflow_id` (`>= 1`). |
| `[40..48)` | 8 B | `logical_ts_ms` | Journaled timestamp delivered to `decide_step` on replay. |
| `[48..52)` | 4 B | `payload_len` | Capped at `<= 1,048,576` (`1 MiB`, well below `RT_BYTES_MAX`). |

### `CMSNAP01` Snapshot Layout & `slot 6` Invariant

`wf_checkpoint` packs `[schema_ver | flags | wal_resume_offset | wf_state_bytes | comp_bytes | timer_bytes | dedup_bytes | child_bytes]` inside `std/streamstore.cm` `CMSNAP01` (`ss_snap_encode` / `ss_snap_decode`). `slot 6 (cfg_digest)` is set to `wf_kind_cfg_digest(workflow_kind_id)` and **remains invariant across compatible schema versions (`v1`, `v2`, `v3`)** so newer workers decode older snapshots before running the schema upcaster chain.

---

## 3. Schema Evolution (`schema.cm`)

`schema.cm` implements pure sequential version migration (`StateV1 -> StateV2 -> StateV3`) through a closed-world compile-time `Registry`:

- `decode_versioned_state(raw, ver, current_ver)` walks `ver -> ... -> current_ver` with zero side effects.
- `ver <= 0` or `current_ver <= 0` fails closed with `Err(WfErr::MalformedEvent)`.
- Future versions (`ver > current_ver`) or missing intermediate upcasters (e.g. `current_ver = 4`) fail closed with `Err(WfErr::SchemaGap)` without mutating workflow state.
- `wf_upcast_snapshot_and_tail` migrates a `CMSNAP01` snapshot and verifies its `WFJ1` tail in one atomic check, aligned with future `R-DER-6` `Upcast` derivation.

---

## 4. 4-Level Coarse Timer Wheel (`timer_wheel.cm`)

Timers from milliseconds up to 30+ days (`2,592,000,000 ms`, 32-day wheel span across `64x1s`, `64x1m`, `64x1h`, `32x1d`) run in pre-allocated storage with `0` idle wakeups and bypass `net_deadline`'s `10^12 ms` socket clamp:

- `tw_journal_and_arm` journals `WFJ_TIMER_ARMED` (`5`) before inserting into the wheel; negative delays return `Err(WfErr::InvalidTimerDuration)`.
- `tw_advance_and_journal` journals `WFJ_TIMER_FIRED` (`6`) and appends 16-byte `(timer_id, fire_ms)` entries to `out_fired`.
- `tw_recover_remaining_ms(fire_wall_ms, recovered_wall_ms, delay_ms)` clamps residual cross-reboot delay to `[0, delay_ms]`, preventing backward or forward NTP `CLOCK_REALTIME` jumps from triggering premature fires or stretching waits.
- Under `--test-clock --seed`, a 30-day `test_clock_advance(2592000000)` completes without intermediate idle wakeups.

---

## 5. LIFO Saga Compensation & `CAIMAUD1` Poison-Pill DLQ (`saga.cm`)

- **Journal-Before-Push / Journal-Before-Pop:** `saga_push_and_journal` derives a deterministic 32-byte compensation `IdempotencyKey` via `idempotent fn wf_derive_comp_idem_key` (`E0408`) and commits `WFJ_COMP_PUSHED` (`10`) before pushing onto the LIFO stack. `saga_record_applied` commits `WFJ_COMP_APPLIED` (`11`) before popping.
- **Crash Replay:** `saga_replay_from_journal` skips every already-applied `WFJ_COMP_APPLIED` entry and resumes the remaining stack strictly LIFO.
- **Overflow-Safe Backoff:** `saga_backoff_ms` computes `min(60000, 100 << min(attempts, 9)) + det_jitter` with zero shift overflow.
- **Poison-Pill Quarantine (`max_attempts = 8`):** On permanent errors or when `attempts >= max_attempts`, `saga_record_failure` emits and verifies a SHA-256 `CAIMAUD1` audit segment (`std/audit.cm` Algorithm 2, `AuAction::Intent` + `AuAction::Outcome`, zero unwrapped `Classified` PII), journals `WFJ_COMP_POISON_PILL` (`12`), marks the workflow `Poisoned`, and clears active stack work. Subsequent deliveries return `Err(WfErr::Poisoned)` in `O(1)` with zero spin loops.

---

## 6. Actor Engine, Quorum Fencing, Signals, Children & Postgres Bridge (`engine.cm`, `pg_bridge.cm`)

1. **Slot Routing & Epoch Fencing:** Workflows hash to 256 actor slots via `mesh_slot_for_key(wf_id) = ch64(wf_id) & 255` (`std/actor_mesh`) and claim/fence epochs through `MeshDirectory` (`wf_engine_claim_grant`, `wf_engine_check_fence`) paired with `std/lease` 3-voter quorum bounds (`lease_config_default`, `lease_valid_until`, `lease_voter_expire`).
2. **Kafka v2 `acks=all` Quorum & Rollover Fencing:** `wf_broker_encode_batch` frames `WFJ1` records in `std/kafka.cm` v2 batches carrying wrap-safe `producerId = (slot_id << 20) + (lease_epoch >> 15)` and `producerEpoch = lease_epoch & 32767` (preserving lexicographic order across `32,767 -> 32,768`). `wf_broker_produce_quorum` enforces 2-of-3 quorum via `wf_repl_hw_2of3`, last-5 sequence dedup, Kafka error `47` (`INVALID_PRODUCER_EPOCH`) on zombie epochs, and error `45` (`OUT_OF_ORDER_SEQUENCE_NUMBER`) on sequence gaps.
3. **External Signals & Deduplication:** `wf_signal_mailbox_new` allocates a bounded capacity-256 `Channel[MeshEnvelope]` (`Fail` policy -> `Err(WfErr::Overloaded)` -> HTTP `503`). `wf_engine_deliver_signal` deduplicates `(workflow_id[16] || signal_id[16])` in a 4,096-entry SwissTable v2 (`wf_dedup_new` / `hk_find_slice` / `hk_upsert_slice`, `0` steady-state heap allocations), journals `WFJ_SIGNAL_RECEIVED` (`7`) before `decide_step`, enforces a monotone `Awaiting -> {Settled, TimedOut}` lattice, and persists/rebuilds the dedup table across `wf_checkpoint` / `wf_recover`.
4. **Child Workflows & `SIGTERM` Drain:** `wf_spawn_child` journals `WFJ_CHILD_SPAWNED` (`8`) and emits `CAMF` `kind=1 (Ask)`; `wf_cancel_children` and `wf_drain_sigterm` emit fenced `CAMF` `kind=7 (Cancel)` carrying `slot_epoch`, flush `CMSNAP01`, and release local slot ownership. Post-`SIGKILL` recovery of `WF_PHASE_CANCELLING` at `epoch + 1` re-emits `CAMF` `kind=7`.
5. **PostgreSQL Fenced Bridge (`pg_bridge.cm`):** `wf_pg_fenced_exec` wraps `std/postgres/fenced.cm` (`pg_fenced_tx`) with `WfPgReq` + `IdempotencyKey`/`IdempotentWitness` and translates `PgError::Fenced` to `Err(ActivityErr::Fenced)`. `WfFencedStore` provides an exact in-memory dual-engine twin for chaos simulation.

---

## 7. 10-Trace Adversarial Chaos Suite (`chaos_sim.cm`)

`std/workflow/chaos_sim.cm` and `prototype/tests/workflow_chaos_10traces.rs` verify all 10 adversarial traces (`T1..T10`, invariants `I1..I10`) across 200 seeds on interpreter, `C via gcc -O2 -ffp-contract=off`, and sanitized C (`ASan+UBSan+LSan`, `detect_leaks=1`):

| Trace | Invariants | Verified Property |
|---|---|---|
| `T1` | `I1, I2, I3` | Crash between side-effect commit and `WFJ1` ack: `0` double-executions, bit-identical `IdempotencyKey` and `decide_step` replay. |
| `T2` | `I4, I6` | 2-vs-1 lease takeover mid-compensation (`32,767 -> 32,768` rollover), both zombie/new-owner interleavings, Kafka `45`/`47`, strict LIFO `[3, 2, 1]`. |
| `T3` | `I1, I5` | NTP `-6 h` / `+12 h` jumps + 30-day (`2,592,000,000 ms`) timer wheel jump, `0` idle wakeups, cross-reboot clamp. |
| `T4` | `I6, I7` | Corrupt/oversized `WFJ1` fail-stop + 100-attempt `503` storm + 50 post-DLQ signals: quarantine at attempt `8`, verified SHA-256 `CAIMAUD1`, `0` spins. |
| `T5` | `I7, I8` | 4-phase adaptive concurrency (`0 ms` non-collapse, 10x step-load `503` shed, deadband `<= 15%`, regime shift). |
| `T6` | `I2, I9` | Hedged-read `race` fast-primary cancel, stalled-primary unwind, same-wave tie, bulkhead + breaker permits (`live_allocs == 0`). |
| `T7` | `I7, I9` | GCRA `INT64_MAX` `ClockOverflow`, fixed `56 + 34*M` table flood (`Reject` & `EvictExpired`), 20 stale pre-`Open` breaker errors ignored in `HalfOpen`. |
| `T8` | `I1, I10` | `v1 -> v2 -> v3` `CMSNAP01` (`slot 6` invariant) + `WFJ1` tail upgrade + fail-closed `SchemaGap` / `MalformedEvent`. |
| `T9` | `I1, I2, I4, I7` | `TimerFired` vs 10x duplicate `Classified[Str]` webhooks, monotone lattice, capacity-256 mailbox `Overloaded` (`503`), post-checkpoint dedup. |
| `T10` | `I4, I6, I9` | Parent + 3 children under graceful `SIGTERM` drain (`CAMF` `kind=7` + `CMSNAP01` + lease release) and `SIGKILL` recovery re-emit + child liveness timer. |

---

## 8. Benchmarks, Profiles & Provenance

Release measurements below follow `DECISIONS.md` 62.3, 73.1, 103.54, and 118.65. Pre-registered budgets `P-W1` and `P-W6` (`docs/design/DURABLE_WORKFLOWS_AND_RESILIENCE_SPEC.md` §10) are measured on `x86_64-linux-gnu`; `bench/primitives/predictions.json` is held untouched on this branch to keep zero file overlap across sibling parallel PRs and sealed on the integration train. `P-W5` (same-zone 3-node NVMe `broker/s1` `acks=all` quorum latency) remains `(unverified)` until measured on a live 3-node NVMe cluster.

### Provenance

- **Compiler commit:** `e3e9bf5c06293cacf4a6907b1a4d2388aacf71d1` (release build `prototype/target/release/caiman-proto`)
- **Back end & flags:** `C via gcc -O2 -ffp-contract=off` (`gcc (GCC) 16.2.1 20260810`)
- **Host:** `Intel(R) Core(TM) i7-10750H CPU @ 2.60GHz`, `x86_64-linux-gnu`
- **Measured UTC timestamp:** `2026-12-29T20:27:36Z` (`caiman-proto bench` + `caiman-proto bench --profile --profile-ms 400`)
- **Tier 1 status:** Native `x86_64-linux-gnu` release run complete; `aarch64-macos` (`MACOS: PASS`) and `aarch64-linux-gnu` VM (`PRE-PUSH: PASS`) run on the Mac merge gate (`DECISIONS.md` 118.64).
- **Benchmarked source SHA-256 digests:**
  - `std/workflow/timer_wheel.cm`: `49809aea645a2e554de21689b95b5d3b30e4bbbb02befd7c00f1556ec2fef872`
  - `std/workflow/engine.cm`: `64325719ac628918ca72b350d2b77d5ad50e5ec0251dd548a588714164412f67`

### Release Measurements (`C via gcc -O2 -ffp-contract=off`, `x86_64-linux-gnu`)

| Id | Benchmark | Scenario | Instructions (`[counters]`) | Wall Time | Total Allocs | Budget |
|---|---|---|---:|---:|---:|---|
| `P-W1` | `timer_wheel.cm` `_tw_bench_30d` | 30-day (`2,592,000,000 ms`) coarse wheel arm + advance, `0` idle wakeups | `10.2k` | `0.95 us` (`0.00095 ms`) | `22.0` (setup + 2 `WFJ1` records) | `< 5 ms` |
| `P-W6` | `engine.cm` `wf_bench_recover_snap_tail(1000)` | `CMSNAP01` (4,096-entry dedup table) + 1,000-event `WFJ1` tail recovery | `7.64M` | `774.6 us` (`0.77 ms`) | `10,196.0` (per-record decode + rebuild) | `< 30 ms` p99 |

*Note on non-benchmarked modules (`DECISIONS.md` 103.54):* `sha256_pure.cm` (`covered-by:workflow_pkg`), `core.cm` (`not-hot`: pure state transitions), `journal.cm` (`covered-by:engine.cm` `wf_bench_recover_snap_tail`), `schema.cm` (`not-hot`: cold failover/deploy upcasting), `saga.cm` (`not-hot`: unwind failure path), `pg_bridge.cm` (`not-hot`: network I/O bound), `chaos_sim.cm` (`not-hot`: test harness).

### CPU Profile Summary (`caiman-proto bench --profile`, 1,000 Hz)

- **`timer_wheel.cm` (`_tw_bench_30d`, 192 samples, `0` heap growth):** `timer_wheel.tw_new` (`19.3%`), `rt_alloc` (`15.1%`, wheel setup), `timer_wheel._tw_bench_30d` (`14.1%`), `[unknown]` (`12.0%`, libc/runtime), `timer_wheel.tw_advance_and_journal` (`9.9%`), `timer_wheel._tw_emit_fired` (`6.2%`). Almost all cost is one-time benchmark setup; the 30-day jump itself runs in `< 1.1 us` with `0` idle ticks.
- **`engine.cm` (`wf_bench_recover_snap_tail(1000)`, 162 samples, `0` heap growth):** `[unknown]` (`33.3%`, libc `memcpy` / `crc32c`), `data.hk_upsert_slice` (`19.1%`), `data._hk_probe_slice` (`8.6%`), `journal.wfj1_decode_at` (`8.0%`), `engine.wf_dedup_encode` (`4.9%`), `rt_free_block` (`3.7%`). Snapshot dedup SwissTable reconstruction and `WFJ1` CRC32C verification account for the bulk of the `0.95 ms` recovery time (`31x` below the `30 ms` `P-W6` budget).
