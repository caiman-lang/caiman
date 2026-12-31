# std/lease: General 3-Voter Quorum Lease & Deterministic Fault-Injection Simulator

Status: current
Area: stdlib
Covers: std/lease/caiman.toml, std/lease/lease.cm, std/lease/voter.cm, std/lease/sim.cm, prototype/tests/lease_pkg.rs

`std/lease/` (`B-2400`) is a layer-2 Caiman package (`package = "lease"`, `depends = ["std"]`, `shared = ["std"]`, `exposes = ["*"]`) providing a 3-voter quorum lease and single-decree commit protocol (CP under partitions), CSPK v1 wire codecs (kinds `16..23`), a durable CRC32C-framed voter log and TCP server, and a 200-seed deterministic simulator (`lease_sim_run`). Every integer on the wire is big-endian.

## 1. Package & Limits

- `std/lease/caiman.toml` declares `layer = 2`, `depends = ["std"]`, `shared = ["std"]`, `exposes = ["*"]`, and `[limits]` (`max_exposed = 200`, `max_fn_lines = 60`, `max_nesting = 4`, `max_params = 6`, `max_file_lines = 500`).
- Dependent packages (e.g. `broker/s1` at `layer = 3`) import `std.lease.lease`, `std.lease.voter`, and `std.lease.sim` and declare `"lease"` in `depends` (with `"std"` in `shared`).
- `std/lease/` contains no `// core:` comments and no `test_clock_advance` calls in library or module test code; test-clock boundary checks run only in scratch test drivers under `--test-clock`.

## 2. CSPK v1 Wire Protocol (Kinds 16..23)

Each frame uses the 12-byte CSPK header (`u32 length` over `kind..end`, `u32 crc32c` over `kind..end`, `u16 kind`, `u16 version = 1`, max frame 16 MiB) followed by the v1 key prefix (`u64 key_hash` from `lease_key_hash(key)`, `u16 key_len` in `1..=1024`, `key` bytes):

| Kind | Name | Body (immediately after `key`) |
|---|---|---|
| `16` | `Prepare` | `i64 epoch \| i64 log_epoch \| i64 log_end` |
| `17` | `Promise` | `u8 ok \| i64 epoch \| i64 promised \| u8 has_acc \| i64 acc_epoch \| i64 acc_holder \| i64 acc_ttl_ms \| u8 has_comm \| i64 comm_epoch \| u16 digest_len \| digest_bytes` |
| `18` | `Accept` | `i64 epoch \| i64 holder \| i64 ttl_ms` |
| `19` | `Accepted` | `u8 ok \| i64 epoch \| i64 promised` |
| `20` | `Renew` | `i64 epoch \| i64 holder \| i64 ttl_ms` (answered with `Accepted` `19`) |
| `21` | `Commit` | `i64 epoch \| u16 digest_len \| digest_bytes` |
| `22` | `Committed` | `u8 ok \| i64 epoch \| i64 promised` |
| `23` | `Release` | `i64 epoch \| i64 holder` (drops active uncommitted lease if `epoch == acc_epoch && holder == acc_holder`; answered with `Accepted` `19`) |

`lease_key_hash(key)` combines `crc32c` (low 32 bits) and a 31-bit masked FNV-1a pass (high 31 bits) into a non-negative 63-bit `Int` without signed overflow. `lease_msg_decode` rejects truncated frames, CRC mismatches, bad versions/kinds, out-of-range key/digest lengths, and `key_hash` mismatches with `Err(LeaseError::InvalidMsg)`.

## 3. Timing, Self-Fencing, and Up-To-Date Election Rule

- **Presets**:
  - `lease_config_default()`: `ttl_ms = 2000`, `renew_ms = 500`, `rho = 1/100`, `delta_ms = 100` (holder window `1880 ms`).
  - `lease_config_cspark()`: `ttl_ms = 10000`, `renew_ms = 3000`, `rho = 1/100`, `delta_ms = 500` (holder window `9400 ms`).
- **Holder validity (`lease_valid`)**: `valid_until_ms = t_send_ms + ttl_ms - ceil(ttl_ms * rho_num / rho_den) - delta_ms`. `lease_valid(g)` returns `g.epoch > 0 && monotonic_ms() < g.valid_until_ms` — strictly `false` at and past `t_send(Accept) + TTL * (1 - rho) - delta`.
- **Voter expiry (`lease_voter_expire`)**: `t_recv_ms + ttl_ms + ceil(ttl_ms * rho_num / rho_den)` (`t_recv + TTL * (1 + rho)`). Because the holder starts its countdown at `t_send` (earlier) and uses `(1 - rho) - delta` while the voter starts at `t_recv` (later) and uses `(1 + rho)`, any holder stops before any voter can expire its lease under bounded clock-rate drift `<= rho`.
- **Up-to-date restriction (`O3=A`)**: `voter_set_watermark(st, key, log_epoch, log_end)` records the voter's local replica `(log_epoch, log_end)`. On `Prepare`, the voter refuses (`Nack`) unless `msg.epoch > promised`, no active accepted lease remains unexpired (`now_ms < expire`), AND `(msg.log_epoch > local_log_epoch) || (msg.log_epoch == local_log_epoch && msg.log_end >= local_log_end)`.
- **Durable voter log**: `voter_handle_durable` writes a `frc_`-framed (u32 len + u32 CRC32C) mutation record and calls `file_sync(f)` before returning the response. `voter_recover` replays the log in bounded chunks and truncates + syncs any torn or CRC-damaged tail.

## 4. Client & Voter API

- **Client (`std/lease/lease.cm`)**: `lease_client_new`, `lease_client_set_voter`, `lease_acquire`, `lease_renew`, `lease_commit`, `lease_release`, plus pure quorum evaluators `lease_quorum_eval_promises` and `lease_quorum_eval_accepts`. Every socket call arms `net_deadline` and clears `net_deadline(0)` on every return path.
- **Voter (`std/lease/voter.cm`)**: `voter_new` (`32,768` hash buckets supporting `>= 10,000` keys), `voter_new_with_buckets`, `voter_recover`, `voter_set_watermark`, `voter_handle_mem`, `voter_handle_durable`, and `voter_serve`.

## 5. 200-Seed Simulator & Verification

`std/lease/sim.cm` exports `lease_sim_run(seeds: Int): Bool` (no `main()`, no `test_clock_advance`), driving 3 voters and 3 competing clients with bounded per-node clock skew (`<= rho`), packet loss, delay/reordering, `2-vs-1` partitions, `1-1-1` partitions, and partition healing, asserting after every step:
- **I1 (Mutual exclusion)**: at most one client holds a valid lease per key at any instant.
- **I2 (Commit uniqueness & monotonicity)**: no two distinct digests commit for the same key, and committed epochs never decrease.
- **I3 (Up-to-date preservation)**: every acquired grant has `(log_epoch, log_end)` at least as fresh as a majority of voters and any prior commit.
- **I4 (Progress after heal)**: after partition heal, a valid lease is acquired within `TTL * (1 + rho) + delta + network_bound`.

Verification in `prototype/tests/lease_pkg.rs`:
- `caiman-proto test --engine both --sanitize` (`CAIMAN_LINT=deny`, `ASAN_OPTIONS=detect_leaks=1`) on `lease.cm`, `voter.cm`, `sim.cm`.
- `--lint-report` with `CAIMAN_LINT=deny` asserting `0 over the limit` on all lint rules.
- `--test-clock` boundary checks on both `interp` and `--run-c`.
- `lease_sim_run(200)` parity across `interp`, `--emit-c --from-mir` (`-O2 -ffp-contract=off`), and sanitized `--emit-c --from-mir` (`-O0 -fsanitize=address,undefined`, `ASAN_OPTIONS=detect_leaks=1`).
- 10,500-key voter table, durable crash recovery with torn-tail truncation, 3-voter TCP failover/recovery, manifest isolation (`E1502`, `E1504`), and `tools/core_map.py --check-generated`.
