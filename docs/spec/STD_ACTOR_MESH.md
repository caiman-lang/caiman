# std/actor_mesh: Distributed Actor Mesh Core, Supervision, Discovery & Elastic Rebalance

Status: current
Area: spec
Covers: std/actor_mesh/caiman.toml, std/actor_mesh/camf.cm, std/actor_mesh/lease_port.cm, std/actor_mesh/directory.cm, std/actor_mesh/host.cm, std/actor_mesh/failover.cm, std/actor_mesh/supervisor.cm, std/actor_mesh/discovery.cm, std/actor_mesh/rebalance.cm

One-line child sentence: `std/actor_mesh` provides the pure-Caiman `CAMF` frame codec, 256-slot lease/CH64 routing shim, monotonic slot directory, bounded-mailbox actor host, OTP-style supervision with `CAIMAUD1` DLQ quarantine, channel-port DNS discovery, HRW elastic wave rebalancing, and fenced failover.

`std/actor_mesh` is a nested layer-2 standard-library package (`package = "actor_mesh"`, `depends = ["std"]`, `shared = ["std"]`, `0` `@foreign` calls, `0` `// core:` comments). Every module executes identically on both the Caiman interpreter and the compiled C back end (`--engine both`).

## 1. Package Layout & Limits

- `std/actor_mesh/caiman.toml`: declares `layer = 2`, `depends = ["std"]`, `shared = ["std"]`, `exposes = ["*"]`, `opaque = ["ActorHost", "MeshDirectory"]`, and `[limits]` (`max_exposed = 200`, `max_fn_lines = 60`, `max_nesting = 4`, `max_params = 6`, `max_file_lines = 500`).
- `std/actor_mesh/camf.cm`: `MeshError`, `CamfFrame`, big-endian `CAMF` frame encoder/decoder (`camf_encode`, `camf_decode`, `camf_frame_next`, `camf_valid_traceparent`), and `NotOwner`/`Gossip` payload codecs.
- `std/actor_mesh/lease_port.cm`: standalone `LeasePort` 256-slot lease table (`LeaseGrant`, `LeaseError`, `lease_acquire`, `lease_renew`, `lease_release`, `lease_valid`, deterministic fault injection hooks) and pure-Caiman overflow-free 64-bit `ch64` hash + `mesh_slot_for_key(key) = ch64(key) & 255`.
- `std/actor_mesh/directory.cm`: opaque `MeshDirectory` 256-slot routing table (`slot 0..255 -> (owner_id, epoch, self_owned, valid_until_ms)`) with monotonic updates (`mesh_dir_claim_local`, `mesh_dir_release_local`, `mesh_dir_on_contended`, `mesh_dir_on_not_owner`, `mesh_dir_on_gossip`, `mesh_dir_encode_gossip`) and `mesh_dir_check_incoming`.
- `std/actor_mesh/host.cm`: opaque `ActorHost` with 1 riverflow per actor, bounded `Channel[MeshEnvelope]` capacity `256` (`Fail` policy), static `Registry` dispatch (`MESH_TEST_HANDLERS`) + exhaustive command `match`, 4,096-entry per-actor `ActorIdem` ring, and `CMSNAP01` snapshot encode/decode (`actor_idem_snapshot_encode`, `actor_idem_snapshot_decode`).
- `std/actor_mesh/supervisor.cm`: `OneForOne` / `RestForOne` supervision (`RestartStrategy`, `ChildRestart`, `ChildExit`, `SupervisorError`, `SupDirective`, `SupChildSpec`, `SupExitCtx`, `SupRecoverArgs`, `DlqQuarantineRecord`), `cap = 256` bounded mailboxes (`MeshError::Overloaded`), `0` steady-state heap allocations on healthy dispatch, integer-`ppm` jittered shift-clamped backoff (`sup_sleep_ms`, `0` `Float`), sliding `max_restarts / window_ms` circular ring (`40 B` at default 5) escalating via `lease_release` + `PauseSlot` and sealing verified SHA-256 `CAIMAUD1` intensity audit records (`sup_on_child_exit_audited`, `sup_verify_audit_frame`), per-child `snap_vb` `CMSNAP01` + WAL tail recovery across `RestForOne` suffixes, and `512 B` `_PoisonTracker` (`32 × 16 B`) sealing 3-strike `CAIMAUD1` SHA-256 DLQ records (`std/audit` + internal pure FIPS 180-4 SHA-256; `PauseSlot` ONLY when `dlq_sink` is full; otherwise replies `SupervisorError::PoisonQuarantined` `[1, 7]` and resumes healthy traffic).
- `std/actor_mesh/discovery.cm`: layer-2 channel-port dependency inversion (`MeshDnsQueryReq`, `MeshDnsQueryResp`, `MeshPeerVerifyReq`, `MeshEndpoint`, `MeshTopology`, `stop_ch: Channel[Int]`) bridging to `std/dns` (`SRV` `_port._tcp.<svc>` with `A`/`AAAA` `dns_resolve_host` fallback on `NxDomain`/empty) and `std/actor_mesh/transport` (mTLS 1.3 + SPIFFE SAN gate), canonical ascending `node_id = ch64(canonical_fqdn + ":" + int_str(port))` sorting, `stabilization_ms` hysteresis, and `<= 4` allocs/poll steady state.
- `std/actor_mesh/rebalance.cm`: zero-alloc `mesh_hrw_owner` (`argmax ch64(slot_be8 || node_id_be8)`) and `mesh_hrw_ranked_owners` (top-3), fixed 3 consensus voters (`VoterQuorumSet`) decoupled from elastic `1 -> 3 -> 10 -> 3` compute pods, `CAMF_KIND_HANDOFF_PREP = 9` wrapped over `CAMF_KIND_DELTA_PUSH = 8` on the wire, and cooperative `CMSNAP01` + `lease_release` + `CAMF_KIND_HANDOFF_PREP` wave handoff (`rebalance_handoff_slot`, `rebalance_handoff_wave`, `WaveBatch`, `rebalance_wave_sleep`, `rebalance_wave_out_new`; `<= 8` slots / `100 ms` wave, `p99 <= 50 ms`).
- `std/actor_mesh/failover.cm`: unified Kafka producer identity (`mesh_producer_id`/`mesh_producer_epoch` preserving 16-bit `32,767 -> 32,768` wrap), `CMSNAP01` + `ledger.ev1` WAL tail replay (`< 30 ms`), rank-staggered (`0 / 40 / 80 ms`) hard-kill failover after `TTL * (1 + rho) = 2,020 ms` (`p99 <= 2,500 ms` `P-N4`), and 3 independent fences (`SelfFence` `1,880 ms`, `broker/s1` `INVALID_PRODUCER_EPOCH = 47` + eager `FenceBarrier`, Postgres `pg_fenced_tx` `PgError::Fenced`).

## 2. Wire Formats & Safety Guarantees

### 2.1 `CAMF` Binary Frame (`camf.cm`, `rebalance.cm`)

Big-endian wire layout:

`u32 total_len | u32 crc32c(kind..end) | u16 kind(1..8) | u16 version(1) | u64 slot_epoch | u64 corr_id | u8 tp_len(0|55) | traceparent[tp_len] | u16 key_len | key[key_len] | body[...]`

- `kind`: `1` Ask, `2` Reply, `3` NotOwner, `4` Gossip, `5` Ping, `6` Pong, `7` Cancel, `8` DeltaPush.
- Cooperative handoff preparation (`CAMF_KIND_HANDOFF_PREP = 9`) wraps its 19-byte payload (`[u8 9 | u16 slot_id | i64 prev_epoch | i64 snap_offset]`) inside `CAMF_KIND_DELTA_PUSH = 8` on the wire so `camf.cm` continues to reject raw `kind = 9`.
- Rejects truncated frames, `total_len < 27` or `> 16 MiB` (`16777216`), CRC-32C mismatches, invalid `kind` or `version != 1`, invalid `tp_len` (anything other than `0` or `55`), invalid W3C `traceparent`, and `key_len` overflowing `total_len` with `Err(MeshError::BadFrame)`.

### 2.2 Lease Defaults, `CH64`, & Directory Fencing (`lease_port.cm`, `directory.cm`)

- Lease defaults: `TTL = 2000 ms`, `renew = 500 ms`, `rho = 1/100`, `delta = 100 ms`; validity ends at `t_send + TTL - TTL/100 - delta` (`1880 ms`), voter expiry at `t_recv + TTL + TTL/100` (`2020 ms`).
- `ch64` computes the exact 64-bit CH64 hash using overflow-free 64-bit bitwise operations (`wrap_add`, `wrap_mul`, `u64_shr`, `u64_rotl`) matching `docs/design/HASH_MEM_SWISSTABLE_FASTPATH_SPEC.md` section 4.3 bit-for-bit on both engines.
- Directory epoch updates are strictly monotonic per slot; `mesh_dir_check_incoming` returns `Err(MeshError::Fenced)` when `self_owned` and `incoming_epoch > local_epoch` (or lease validity expired), and `Err(MeshError::NotOwner(owner_id, local_epoch))` when not owner or `incoming_epoch < local_epoch`.

### 2.3 Bounded Mailbox, Idempotency Ring, Supervision & DLQ (`host.cm`, `supervisor.cm`)

- Every actor mailbox is `channel(256, Fail)`. When full, `mesh_submit` / `mesh_ask` / `sup_child_submit` immediately returns `Overloaded` without blocking.
- `actor_host_spawn` (`with Spawn, Suspend, Clock`) gates every incoming `Ask` against `mesh_actor_gate(..., monotonic_ms())`, rejecting expired leases with `Err(MeshError::Fenced)`.
- `supervisor.cm` keeps a `512 B` `_PoisonTracker` (`32 × 16 B`: `[env_hash_ch64: 8 B | fail_count: 4 B | last_ms: 4 B]`) and a `40 B` restart timestamp ring (`max_restarts = 5`) per child. Healthy dispatch runs with `0` heap allocations; 3rd identical fault seals a SHA-256 `CAIMAUD1` record via `std/audit` (`AU_ALGO_SHA256 = 2`) and pushes `DlqQuarantineRecord` to `dlq_sink`, pausing the slot fail-closed ONLY when `dlq_sink` is full. Intensity-ring breaches seal a `"sup.intensity"` `CAIMAUD1` record onto `audit_ch` alongside `lease_release` and `PauseSlot`.
- `RestForOne` cancels `[k-1 .. i+1]` in reverse LIFO order, sleeps integer-`ppm` `backoff_ms` via `sup_sleep_ms`, and recovers every child `[i .. k-1]` forward FIFO from its `CMSNAP01` entry in `snap_vb` + `ledger.ev1` WAL tail (`< 30 ms`).

## 3. Verification

- `caiman-proto test --engine both --json std/actor_mesh/{camf,lease_port,directory,host,supervisor,discovery,rebalance,failover}.cm`
- `caiman-proto --lint-report --lint-deny std/actor_mesh/{camf,lease_port,directory,host,supervisor,discovery,rebalance,failover}.cm`
- `cargo test --test actor_mesh_pkg`
- `cargo test --test actor_mesh_mtls_failover`
- `cargo test --test actor_supervisor_pkg`
- `cargo test --test actor_dns_discovery`
- `cargo test --test actor_elastic_hpa_sim`
