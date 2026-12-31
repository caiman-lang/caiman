# std/authz: unforgeable Capability witnesses, RBAC + ABAC + tenant isolation, and fail-closed CAIMAUD1 AuditSink

Status: current
Area: spec
Covers: std/authz/caiman.toml, std/authz/codec.cm, std/authz/crypto_ops.cm, std/authz/authz.cm, prototype/tests/authz_pkg.rs

`std/authz/` (`layer = 4`, `depends = ["std", "crypto", "auth"]`, `shared = ["std", "auth"]`, `B-2466`, `B-2467`) turns authorization and audit logging into compile-time structural requirements at `+0` keywords, `+0` contextual words, `+0` error codes, and zero `[foreign.*]` C shims. Sensitive domain, repository, and broker boundary functions require `cap: borrow Capability`, and omitting the witness, passing an unverified type, forging or mutating an opaque witness, or printing/logging subject PII fails compilation.

Design and threat model: `docs/design/ENTERPRISE_AUTH_KMS_AND_CAPABILITY_AUTHZ_SPEC.md` section 5 and `docs/reviews/AUTH_KMS_THREAT_MODEL_AND_ADVERSARIAL_REVIEW.md`.

## 1. Opaque witnesses and compile-time guarantees (`B-2466`)

`std/authz/caiman.toml` declares `opaque = ["Capability", "AuthProof", "PolicyStore", "SubjectRegistry", "AuditSink"]`. Both `AuthProof` and `Capability` are `unique type`s embedding `Classified[Str]` (`sub`, plus `workload_uri` in `AuthProof`), closing the `docs/spec/PACKAGES.md` print/equality gap on opaque types:

| Attempt outside `std/authz` | Compiler Error | Rule |
|---|---|---|
| Construct literal, read/write field, or destructure `Capability`, `AuthProof`, `PolicyStore`, `SubjectRegistry`, or `AuditSink` | `E0706` | `R-VIS-6` |
| Omit `cap: borrow Capability` on a protected call | `E1403` | `R-TYP-3` |
| Substitute `AuthProof`, `Int`, or `Str` for `borrow Capability`, or compare `cap1 == cap2` | `E1401` | `R-TYP-1` / `R-SND-6` |
| Pass `Capability` or `AuthProof` to `print`, `eprint`, or `log` | `E0406` | `R-SND-6` |
| Pass `Capability` or `AuthProof` to `disk_write` | `E1002` | `R-DER-2` |
| Leave `AuditSink` unclosed on any exit path | `E0107` | `R-OWN-7` |
| Reference `__cls_audit_send` or `__cls_unwrap` outside `std/classified.cm` | `E1501` | `R-VIS-1` |
| Add a `Permission` or `Role` enum variant without mapping `fn bit(self): Int` | `E1407` | `R-MAT-2` |

`std/authz` exposes three `borrow` readers on `Capability` (`authz_cap_perm`, `authz_cap_audit_seq`, `authz_cap_tenant`) and never unwraps `Classified[Str]`; subject digests inside `AuthProof` come from `std/auth`'s keyed `principal_sub_hmac(p, sub_pepper)`.

## 2. Signed policy/subject bundles, dual-epoch binding, and RBAC + ABAC evaluation

- **Signed bundle loading (`hmac_sha256` + `ct_equal`):** `authz_policy_load_signed` and `authz_registry_load_signed` verify 32-byte `HMAC-SHA256` tags in constant time (`InvalidBundleMac` on mismatch), refuse epoch rollbacks `< min_epoch` (`PolicyStale`), flatten role hierarchies via `std.acl.acl_policy_flatten` (`ACL_HIER_DEPTH = 8`), and seal 32-byte `SHA-256` digests. Every in-memory mutation bumps `epoch` monotonically.
- **Fail-closed evaluation order (`authz_authorize`):**
  1. Live `SubjectRegistry` lookup verifying `(registry_id, subject_epoch)` and matching `roles_mask`, `clearance`, `tenant_digest`, and `workload_digest` (`SubjectStale` on role revocation or epoch bump).
  2. Dual-clock token freshness: checks both `wall_clock_ms() <= proof.token_exp_wall_ms` and `monotonic_ms() <= proof.token_exp_mono_ms` (`Expired`), preventing NTP backward jumps from reviving expired proofs.
  3. Flattened 64x64 RBAC check (`0 <= perm.bit() <= 63`, `PolicyDenied`).
  4. Fail-closed zero-byte ABAC slot evaluation: unconfigured rule bytes (`0`) refuse access (`PolicyDenied`) and default `require_same_tenant = true` and `prod_only = true`; checks `EnvStage` (`EnvMismatch`), `min_clearance` / `required_clearance` (`ClearanceTooLow`), SPIFFE/mTLS workload digest (`WorkloadMismatch`), constant-time tenant isolation via `ct_equal` (`TenantMismatch`), and SoD precondition (`SameDuty` if `require_sod_approval` is true on direct `authz_authorize`).
  5. Clamps minted `Capability` expiry to `min(proof.token_exp_*, now_* + rule.ttl_ms)` and binds `target_resource_id` (`AUTHZ_RESOURCE_ANY = -1` when wildcard is configured).
- **Constant-time Separation of Duties (`authz_approve`):** Verifies both `author` and `approver` proofs against the live `SubjectRegistry` and checks `!ct_equal(author.sub_digest, approver.sub_digest)` (never variable-time `cls_same_str`), logging `AuAction::Deny` and returning `Err(AuthzError::SameDuty)` when equal, or logging `AuAction::Approve` and setting `sod_verified = true`.
- **Audited cross-tenant override (`authz_authorize_cross_tenant[A, P]`):** Requires both `admin_perm: A` and `target_perm: P` with `allow_cross_tenant == true` and `req.ticket_id > 0`, synchronously recording `AuAction::Approve` (`"xtenant_override"`) before minting `Capability` pinned to `target_perm.bit()` and the single target tenant.
- **Boundary re-check (`authz_require` / `authz_require_bit`):** Re-verifies live `policy.epoch`, `policy.digest`, live `reg.epoch`, `perm_bit`, `expected_env`, `target_resource_id`, dual clocks, `audit_seq >= 1`, `sod_verified`, and `target_tenant` digest at every protected repository/domain entry point.
- **Pure dual-engine evaluation suite:** Pure-Caiman evaluation helpers (`authz_pure_*`, zero `Foreign` effects) execute identical RBAC, ABAC, epoch, dual-clock, tenant, SoD, and `authz_require` logic across both `--seed` interpreter and `--engine c` builds.

## 3. Fail-closed `AuditSink` over `CAIMAUD1` (`B-2467`)

- **Atomic single-channel protocol (`Channel[AuditCmd]`):** `opaque resource type AuditSink closes AuthzError` (`on_unwind(self) deadline 1000`) is created solely by `authz_audit_spawn` using an internal `Block` channel (external callers cannot supply `DropOldest` / `DropNewest` channels). Each `AuditCmd` bundles `{ draft: Bytes, reply: Channel[Int] }` (`reply` is a per-call `channel(1, Block)`), eliminating mutex leaks and split-channel desynchronization on riverflow cancellation.
- **Synchronous `CAIMAUD1` `AU_ALGO_SHA256` (`2`) persistence:** The dedicated writer riverflow clamps labels to `<= 64` bytes (`AU_MAX_LABEL`), chains 32-byte SHA-256 digests (`au_header_seal`, `au_entry_body_w`, `au_digest_input`, `au_entry_seal`), writes direct `Login`, `Approve`, `Deny`, and `RuleChange` records (`link = 0`, never leaving unpaired `Intent` records so `AU_MAX_OPEN = 1024` is never exhausted across `> 2,000` grants and `in_doubt` stays `0`), and calls `file_sync` before sending `seq >= 1` on `cmd.reply`. If the writer fails or closes, `authz_authorize` fails closed with `Err(AuthzError::AuditUnavailable)` and mints no `Capability`.
- **Deadline-bounded variant (`authz_authorize_with_deadline`):** Uses non-blocking queue admission and wraps only `recv(rep)` in `race`, guaranteeing zero mutex leaks and zero reply desynchronization under timeout cancellation.
