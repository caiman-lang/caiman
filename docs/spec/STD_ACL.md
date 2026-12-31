# std/acl: access control, re-checked grants and separation of duties

Status: current
Area: std
Covers: std/acl.cm, std/caiman.toml, prototype/tests/testing/std/acl_341_policy_t.cm, prototype/tests/testing/std/acl_341_check_t.cm, prototype/tests/testing/std/acl_341_approve_t.cm, prototype/tests/testing/std/acl_341_sod_t.cm, prototype/tests/testing/std/acl_341_tab_t.cm, prototype/tests/testing/std/acl_376_hier_t.cm, prototype/tests/acl_341.rs, prototype/tests/acl_341_pkg/forge/app/main.cm, prototype/tests/acl_341_pkg/forge_principal/app/main.cm, examples/acl_payments.cm

`std/acl.cm` (lane 341, B-983, DECISIONS 117.341, BANKING_FRAMEWORK 2.5) lets a bank's engine show who may do what, and that the author of a rule change or a payment instruction is not its approver. It is a plain library written in Caiman: no builtin, keyword, effect or error code, and `std/caiman.toml` marks `Principal` and `Granted` opaque. User capabilities (R-EFF-4) are not built and nothing here needs them.

## 1. Unforgeable opaque witnesses (`Principal`, `Granted`) and `Approval`

`std/caiman.toml` lists `opaque = ["Principal", "Granted", "SubjectTab"]`, making `Principal`, `Granted`, and `SubjectTab` **unforgeable opaque witnesses** outside package `std` (including the default package `main`). Any struct literal (`Principal { ... }`, `Granted { ... }`, `SubjectTab { ... }`), field access, or pattern destructuring on them outside `std` is rejected at compile time with `E0706` (pinned by `prototype/tests/acl_341.rs`, trees `prototype/tests/acl_341_pkg/forge`, `forge_principal`, and `forge_tab`), and passing raw `Bytes` to `acl_tab_find` is rejected with `E1401`.

- **Only constructors outside `std`:** `acl_tab_find` (over a `SubjectTab` populated by `acl_tab_add`) is the only way for callers outside `std` to obtain a `Principal`, and `acl_authorize` / `acl_authorize_bit` are the only way to obtain a `Granted`. `acl_tab_find` validates `_acl_principal_ok` before returning `Some(Principal)`.
- **Three `borrow` readers (the 3-getter limit, `DECISIONS 116.157 V3`):** `std/acl.cm` exposes exactly three field readers — `acl_principal_id(p: borrow Principal): Int`, `acl_principal_roles(p: borrow Principal): Int`, and `acl_granted_perm(g: borrow Granted): Int`. Callers cannot inspect or forge `Granted.who`, `Granted.policy`, or table/epoch bindings directly; `acl_check` and `acl_check_tab` compare them inside `std`.
- **Re-check as defence in depth:** `acl_check(policy, who, g, bit)` returns true only when `g` names `who` and `bit`, matches the digest of `policy` as it is now, matches `who`'s table/epoch binding, and `policy` still grants `bit` to the roles of `who` now. `acl_check_tab(policy, tab, who, g, bit)` and `acl_authorize_tab` / `acl_authorize_bit_tab` additionally bind `Principal` (`tab_id`, `epoch`) and `Granted` (via zero-overflow 31-bit folded seal `(policy_digest, tab_id, epoch)`) to the live `SubjectTab`, rejecting stale `Principal` snapshots from earlier epochs even if a role is revoked and later re-granted. Even though `Granted` cannot be forged by a struct literal, a policy change or revoked role invalidates an older `Granted` at `acl_check` / `acl_check_tab`.
- **Policy revocation epoch (`B-1064`):** `acl_authorize_epoch(policy, who, p, epoch)` / `acl_authorize_bit_epoch(policy, who, bit, epoch)` bind the `Granted` witness to a caller-supplied monotonic policy epoch (`0 <= epoch <= 2147483646`), and `acl_check_epoch(policy, who, g, bit, epoch)` verifies both the policy digest and the epoch seal. Because un-epoched grants leave the upper 32 bits of `Granted.policy` at zero while epoch seals add `(epoch + 1) * 2^32`, revoking a permission and later re-allowing the exact same policy bytes at a higher epoch invalidates all grants from earlier epochs (and legacy `acl_check` rejects epoch-bound grants while `acl_check_epoch` rejects legacy grants). Out-of-range epochs (`epoch < 0` or `epoch > 2147483646`) fail closed (`Err(Denied::BadPolicy)` from authorize, `false` from check).
- **`Approval` stays transparent:** `Approval` is intentionally excluded from `opaque` so callers can inspect and log its separation-of-duties fields (`subject`, `author`, `approver`, `perm`, `policy`) as a log-verified separation-of-duties record (`acl_approve`, `acl_rec_push`, `acl_sod_check`).

For an application: the trusted authentication boundary owns a `SubjectTab` (`acl_tab_new` or `acl_tab_new_id`) populated via `acl_tab_add` and resolves principals with `acl_tab_find`, authorizes actions with `acl_authorize`, and passes the opaque `Principal` and `Granted` witnesses to sensitive functions that call `acl_check_tab(policy, tab, who, g, bit)` (or `acl_check`). Legacy `acl_check` never consults any subject table (any valid `id` matching `Granted.who` works; `acl_check_tab` is what verifies the live `SubjectTab`), and `acl_approve` accepts any two distinct invented valid principal ids in the `Principal` witnesses it receives (without consulting a subject table). Policy and hierarchy buffers remain plain `Bytes`: whoever can write those buffers can write the policy (outside the witness boundary).

```
check !acl_check(bytes_new(0), teller, g, 1);
match acl_authorize(p, teller, Perm6::Move) {
    Ok(g2) => { check acl_check(p, teller, g2, 1); },
    Err(_) => { check false; },
}
```

(from `acl_341_check_t.cm`). The digests used by `acl_policy_digest` and `acl_tab_digest` are the CRC-32C of the table, a placeholder: there is no SHA-256 or HMAC in std yet (lane 317). They detect a change by accident, not by an attacker; no tamper-evidence is claimed.

## 2. Separation of duties

`acl_approve(policy, subject, author, approver, p)` returns `Result[Denied, Approval]`:

1. the approver must hold the permission (`Denied::NoPermission`, or `NoSuchRole` for an approver with no role at all); this is checked first;
2. the author must be a valid principal (`Denied::BadPrincipal`);
3. `approver.id != author.id`, else `Denied::SameDuty`.

`subject` is an id chosen by the application (a rule-set hash, an instruction number). The `Approval` records both ids, the permission bit and the digest of the policy, so an approval under an older policy can be told apart.

`acl_sod_check(log)` checks a plain log of fixed-size records. A record is 40 bytes: five big-endian 8-byte fields `seq`, `kind` (1 author, 2 approve, 3 act), `principal`, `subject`, `perm`. `acl_rec_push(log, seq, kind, principal, subject, perm)` appends one when `principal >= 0` and `0 <= perm <= 63` (refusing invalid principal or permission values without mutating `log`). The answer is the `seq` of the first violating record, `-1` when there is none, and `-2` for a violation that has no usable `seq`. The rules:

- `seq` is not negative and increases from record to record (a negative `seq` is `-2`; a `seq` that does not increase is reported with its own `seq`);
- `principal` is non-negative and `perm` is in `0..=63` (otherwise the record is a violation at its `seq`);
- an author record is always allowed;
- an approve record needs an earlier author record with the same `(subject, perm)` and a different principal;
- an act record needs an earlier approve record with the same `(subject, perm)`;
- any other kind is a violation;
- a log whose length is not a multiple of 40 has an incomplete last record, which is a violation (`-2`, after the full records have passed).

The checker never stops the program for any log (the index is a table of at most 2^28 bytes, 1.6 to 3.2 times the log; a host that refuses that memory fails the allocation and stops the program, which the scan it replaced could not do). It makes one pass over the log with a `(subject, perm)` index held in one local `Bytes` (32 bytes a slot, at most 2^28 bytes; lane 428, B-1080), so its cost grows in step with the number of records and gives the same answers as the scan it replaced. `_acl_sod_slot` mixes all 64 bits of `subject` and `perm` with zero-overflow multiplicative/splitmix folding (B-1627), so structured logs whose subjects are equal in their low bits (such as `k * 2^29`) stay O(1) expected per lookup; however, the mix uses fixed constants rather than a keyed hash, so a caller that takes subjects from an untrusted party capable of crafting hash collisions should still hash them with a keyed hash first. The audit log of lane 311 (B-981) is a separate piece; `acl_sod_check` is the rule over a plain list, and a caller feeds it one record per event (`seq`, kind, the principal id, the subject id, the permission bit).

```
// "1111 2212 3213": author p1, approve p2, act p2, same subject: -1
// "1111 2112": the author approves their own: 2
```

(from `acl_341_sod_t.cm`: each record is written `kpsq`, kind, principal, subject, seq).

## 3. Permissions and roles are the application's enums

The library works on bits behind two traits, because generic structs and enums do not exist. The application writes its own enums and maps each variant to a bit with an **exhaustive `match`**, so a new variant without a bit is a compile error (E1407):

```
impl Permission for Perm6 {
    fn bit(self): Int {
        match self {
            Perm6::View => 0,
            Perm6::Move => 1,
```

(from `acl_341_policy_t.cm`). A permission bit is 0 to 63 and a role bit is 0 to 61. A bit outside its range makes `acl_authorize`, `acl_approve` and the role functions answer `Denied::BadPolicy` and never stop the program. `acl_authorize_bit(policy, who, bit)` is the non-generic core; `acl_authorize(policy, who, p)` takes a value of the application's permission enum.

## 4. Policy, principals and the answers

- A `Principal` is `{ id, roles }`: `id` is at least 0 and `roles` is a set of role numbers 0 to 61, held as a sum of powers of two (so it is in 0 to 2^62 - 1). `acl_role_has`, `acl_role_add` and `acl_role_drop` work on that set.
- A policy is one `Bytes` of 4,096 bytes: byte `role * 64 + permission` is 1 when the role holds the permission. `acl_policy_new()` is all zero and **deny by default**. `acl_policy_allow` and `acl_policy_deny` answer false and change nothing for a role or permission out of range or a table of the wrong size. `acl_allow` and `acl_deny` take the application's enums.
- `acl_authorize_bit` answers, in this order: `BadPolicy` (a table of the wrong size, a bit outside 0 to 63), `BadPrincipal` (an id below 0, a role set out of range), `NoSuchRole` (no role at all), `NoPermission`, else a `Granted` with the id, the bit and the digest of the policy. A principal with several roles holds the union of their permissions. A role hierarchy (section 8) is turned into a plain policy before any of these functions see it.

## 5. Subject table

A `SubjectTab` is an opaque directory mapping an authenticated subject (for example a certificate subject) to a principal. `acl_tab_new()` (or `acl_tab_new_id(id)`) is empty at `acl_tab_epoch(t) == 1`; `acl_tab_add(t, subject, id, roles)` is false (and changes nothing) for a duplicate subject, an empty subject, a subject over 255 bytes, a table that already holds 1,024 entries, a damaged table, an id below 0, a role set out of range, or a duplicate principal id with a divergent role mask; `acl_tab_set_roles(t, id, roles)` updates the role mask of `id` across its entries and increments `acl_tab_epoch(t)` monotonically (invalidating cached `Principal`/`Granted` witnesses issued via `acl_authorize_tab` even if the same roles are later restored); `acl_tab_find(t, subject)` answers `Option[Principal]` after validating `_acl_principal_ok`; `acl_tab_count(t)` returns the entry count; `acl_tab_digest(t)` is the placeholder digest, to be hashed into the audit log at start (BANKING 2.5). A linear scan is enough at this size; each entry is `[length][subject][id: 8 bytes][roles: 8 bytes]`.

## 6. Example

`examples/acl_payments.cm` runs on both engines and prints the same text: a teller is granted `MoveMoney` and the sensitive function re-checks it, an auditor is denied, a `Granted` issued for the teller is refused by the re-check when presented for the auditor, two people approve a rule change, the same person is refused as author and approver, `acl_sod_check` passes a valid log and names the seq of an act without an approval, the policy is changed so that the old grant fails, and a subject is looked up in a table. 28 public functions (the 19 of lane 341, the 6 of the hierarchy in section 8, and the 3 opaque readers of PV-2), each with a `// core:` annotation. The example does not use the hierarchy; the tests of section 8 do.

## 7. What is not built

- SHA-256 or HMAC digests of the policy and the subject table need lane 317.
- mTLS subject extraction is B-967; this file only maps a subject to a principal.
- Feeding `acl_rec_push` from the audit log is lane 311 (B-981).
- Rules as data with two-person activation (B-988) will use `acl_approve` and the separation-of-duties check.
- Time-limited grants (B-1064) and user capabilities (R-EFF-4) carrying permissions. The role hierarchy is built (section 8); several parents per role, and a hierarchy that appears in the digest apart from the effective policy, are not.

## 8. Role hierarchy (lane 376, B-1081)

Without a hierarchy a role holds exactly its own row of the policy, so "an approver can do everything a teller can" means writing every teller permission twice. A second small table, the **hierarchy**, gives each role at most one parent. A role then holds every permission of its own row, of its parent's row, of its parent's parent's row, and so on (the child inherits from the parent, never the other way). The functions of sections 2 to 4 are not changed: `acl_policy_flatten(policy, hier)` turns the two tables into the plain 4,096-byte policy they already read.

- **Table format.** A hierarchy is a `Bytes` of 64 bytes. Byte `r` is 0 when role `r` has no parent, else the parent's role number plus one (1 to 62; roles are 0 to 61). Bytes 62 and 63 belong to no role and are never followed (they must still be at most 62). `acl_hier_new()` is 64 zero bytes (no links).
- **Depth.** `ACL_HIER_DEPTH` is 8: a role may have at most 8 ancestors, that is, following the parents from any role ends at a role with no parent within 8 steps. Role 8 under role 7 under ... under role 0 is the longest chain of roles 0 to 8; a ninth link is refused. The bound keeps every walk, and flatten, at most 62 roles by 8 ancestors by 64 permissions (31,744 byte steps).
- **Setting a link.** `acl_hier_set(h, role, parent)` writes the link, then checks every role's chain (62 walks of at most 9 steps); if any chain does not end within `ACL_HIER_DEPTH` steps (a cycle, a chain that is too deep, or a descendant of `role` whose chain became too deep) it puts the old byte back and answers false. It is also false, with no change, for a table that is not 64 bytes, a role or parent outside 0 to 61 and `role == parent`. It answers true when the link is set, also when it replaces an older parent. A table that already holds a bad link is refused too, until a drop or a valid set repairs it. `acl_hier_drop(h, role)` clears the link (true for a 64-byte table and a role of 0 to 61, also when there was no link). `acl_hier_parent(h, role)` answers the parent's number or -1 (no parent, a role out of range, a table of the wrong size). `acl_inherit(h, child, parent)` is `acl_hier_set` through the application's `Role` enum, like `acl_allow` is of `acl_policy_allow`.
- **Flatten.** `acl_policy_flatten(policy, hier)` answers `Result[Denied, Bytes]`. `Err(Denied::BadPolicy)` for a policy that is not 4,096 bytes, a hierarchy that is not 64 bytes, a hierarchy byte above 62, or any role whose chain does not end within `ACL_HIER_DEPTH` steps (the cycle or the chain of nine that someone wrote into the bytes by hand; a walk always ends). Otherwise `Ok(effective)`: a new 4,096-byte table in which the row of each role is the byte-wise union of its own row and its ancestors' rows (a cell counts as held only when it is 1, as everywhere in this file; a cell of another value is copied as it is in the role's own row and never passes down). The input policy is not changed, rows 62 and 63 are copied as they are, and with a hierarchy of 64 zero bytes the result has the bytes of the policy.
- **What the cycle returns.** False from `acl_hier_set` and `acl_inherit`; `Err(Denied::BadPolicy)` from `acl_policy_flatten` for a table that was edited by hand.
- **Plain `Bytes`, so forgeable.** The hierarchy is a plain `Bytes`, like the policy and the subject table: whoever can write it can write the hierarchy, and a package can build one without `acl_hier_set` (section 1 explains the same limit for `Granted` and `Principal`). The checks in flatten make a bad table fail closed; they do not make the table trustworthy.
- **The flow.** Call `acl_policy_flatten` when the policy loads or changes, not per request (a cost of one pass over at most 31,744 byte steps and one 4,096-byte allocation), and pass the result to `acl_authorize`, `acl_check`, `acl_approve` and `acl_policy_digest`. A `Granted` issued under a flattened policy is re-checked against the same flattened policy, and its digest covers the effective rights: a hierarchy change that changes any effective permission changes the digest, so an old `Granted` fails; a change that adds no effective right leaves the digest equal.

```
check acl_inherit(h, Role3::Boss, Role3::Senior);
check dcode(acl_authorize(p, boss, Perm3::Move)) == 2;          // the raw policy: NoPermission
check dcode(acl_authorize(flat(p, h), boss, Perm3::Move)) == 0; // the flattened one: Granted
```

(the shape of the rows in `acl_376_hier_t.cm`, which also compares `acl_policy_flatten` with an independent one-parent-at-a-time walk on 12 seeded trees.) Several parents per role would need a second table, not a change of this one; time-limited grants (B-1064) and user capabilities (R-EFF-4) stay open. The bench reason code of the six new ids is `no-bench` (flatten runs when a policy loads, not per request).
