# GDPR/PCI PII firewall and CI audit gate

Status: current
Area: operations
Covers: std/classified.cm, std/classified_money/classified_money.cm, std/authz/authz.cm, prototype/src/audit.rs, docs/spec/LANG_AUDIT.md, docs/spec/STD_CLASSIFIED.md

Keep personal and card data out of logs and out of places it was never meant to go, and prove it in CI. `classify` wraps a value in `Classified[T]`, which is erased at run time: display is an explicit mask call, and `print`, `log`, `eprint` and `==` on a wrapped value are compile errors. The capability audit then lists every reveal, every comparison, every dropped error and every network peer, and fails when a peer is not on the configured list.

## When to use

- A service stores a card number, a national identifier, an address or an amount that must not appear in a log, a metric or an error message.
- A compliance review asks which functions can reach the disk, the network, the clock, randomness or foreign code, and which peers a binary may open.
- A change widened what a program can touch and the review must see it before the merge.

## Preconditions

- The values are wrapped where they enter the program (`classify`), and no code unwraps them except the audited reveal.
- An audit channel of `RevealEntry` exists, with a policy that does not drop entries.
- For the CI gate, a baseline JSON from the last accepted revision and a peers file listing every allowed `host:port`.

## Steps

### 1. Wrap, mask, compare and reveal

<!-- caiman-check: run $PROTO $PROG -->
```caiman
import std.classified;

pub fn main() with Suspend {
    let audit: Channel[RevealEntry] = channel(8, Block);
    let pan = classify("4111111111111111");
    print("masked", cls_mask_last(pan, 4));
    match cls_reveal_str(pan, audit, 7, 1, 42, 3) {
        Ok(raw) => { print("revealed length", len(raw)); },
        Err(_) => { print("reveal refused"); },
    }
    let entry = recv(audit);
    print("audit principal", entry.principal);
    print("audit object", entry.object);
}
```

- `cls_mask_full(c)` answers `****` for every value, the empty one included. `cls_mask_last(c, k)` answers `****` plus the last `k` bytes, with `k` clamped to 0 to 4 and plain `****` for a value shorter than 8 bytes.
- `cls_same_str(a, b)` and `cls_same_int(a, b)` compare without a reveal and write no audit entry. They are an oracle and are not constant time.
- `cls_reveal_str(c, audit, principal, kind, object, reason)` and `cls_reveal_int` queue one `RevealEntry` first and release the value only if the entry was accepted. The entry holds who, what kind, which record and why; the value itself is never in it.
- The reveal is refused with `AuditFail::Refused` when the channel would drop the entry (a full `Fail`, `DropNewest` or `DropOldest` channel); a full `Block` channel makes the reveal wait instead.
- `std/classified_money` wraps money the same way: `cls_classify_money128`, `cls_classify_money_minor`, `cls_mask_money128`, `cls_same_money_minor`, `cls_reveal_money128`, and `cls_audit_reveal_frame` to seal an entry into an audit frame.

### 2. A wrapped value cannot be printed

<!-- caiman-check: fail E0406 $CAIMAN check $PROG -->
```caiman
import std.classified;

pub fn main() {
    let pan = classify("4111111111111111");
    print(pan);
}
```

The compiler answers `error[E0406]` and names the mask calls. `caiman explain E0406` prints the rule and a fixed version. The raw unwrap `__cls_unwrap` is refused outside the toolchain's own `std` (`E1501`).

### 3. Record the baseline and the allowed peers

```bash
prototype/target/release/caiman-proto --audit --json src/main.cm > scratch/audit-base.json
```

The peers file holds one `host:port` per line; `#` starts a comment and blank lines are ignored. A line that is not `host:port` makes the command exit 2 and name the line.

```text
# peers allowed for this service
127.0.0.1:5432
```

### 4. Run the gate

```bash
prototype/target/release/caiman-proto --audit --check-peers scratch/peers.txt src/main.cm
prototype/target/release/caiman-proto --audit --diff scratch/audit-base.json --fail-on-widening --check-peers scratch/peers.txt src/main.cm
```

- `caiman audit` and `caiman report audit` print the same listing from the SDK binary.
- A connect site whose literal `host:port` is in the file prints `peer-check=ok` and the command exits 0. A site that is not in the file prints `peer-check=FAIL` and the command exits 1. A host held in a variable, read from configuration or computed is `dynamic`, and therefore `FAIL`.
- Without `--check-peers` every peer row is `n/a` and the exit is 0.
- `--diff` compares the baseline with the current program while ignoring line shifts and prints `audit-diff: summary widened=<n> narrowed=<n> status=<UNCHANGED|NARROWED|WIDENED>`. With `--fail-on-widening` it exits 1 when anything widened. A malformed baseline, an unreadable file or another schema exits 2.
- `--audit --classes` prints the class of every network builtin, so a new builtin cannot slip past the peer check unnoticed.

### 5. Read the rows that matter

| Row | Meaning |
|---|---|
| `reveal <pkg> <fn> line=<n> via=<callee>` | a classified reveal, found by name |
| `compare <pkg> <fn> line=<n> via=<callee>` | an equality on classified values that writes no entry |
| `auditchan <pkg> <fn> line=<n> policy=<DropNewest\|DropOldest>` | an audit channel that can lose entries |
| `discard <pkg> <fn> line=<n> callee=<name>` | a dropped error |
| `peer <pkg> <fn> line=<n> kind=<connect\|listen\|other> host=<h> port=<p> peer-check=<ok\|FAIL\|n/a>` | a network site |
| `foreign: <row>` | a declared foreign function, with its reason |
| `summary functions=<n> sites=<n> peers=<n> foreign=<n> markers=<n> discards=<n> reveals=<n> compares=<n> auditchans=<n> ...` | the totals |

A connection made inside C code behind a foreign function is not a peer row; it appears only as a `foreign` row, and the C source is read by a person.

## Verify

- The masked value in a log is `****` or `****` plus at most four trailing bytes; the audit channel holds one `RevealEntry` per reveal.
- The audit listing shows one `reveal` row per reveal call in your package, no `auditchan` row, and every `peer` row with `peer-check=ok`.
- The diff against the accepted baseline prints `status=UNCHANGED` or `status=NARROWED`; a `WIDENED` status blocks the change until it is reviewed.
- `caiman check src/main.cm` exits 0, so no wrapped value reaches `print`, `log` or `==`.

## Rollback

- The firewall is compile-time, so there is nothing to switch off at run time. Removing `classify` restores plain values and removes the protection; do it only with the owner's approval.
- To relax the CI gate, revert the step in the workflow. The baseline JSON stays as the record of what was accepted.
- A refused reveal (`AuditFail::Refused`) means the audit channel was full and dropping; fix the channel policy rather than retrying in a loop.

## Not on this version

- No build step fails on a peer-check failure by itself: the audit command exits 1 and the CI job must fail on that exit code.
- No automatic detection of personal data: a value is protected because the program wrapped it.
- The `classified-fields` row prints the manifest `classified_fields` list of each package and `none` when the manifest has none.
- Nothing prevents a revealed value from being logged afterwards; a reveal is audited, not censored.
- `cls_same_str` and `cls_same_int` are not constant time, and the comparison is not audited.

## See also

- [Language audit](../spec/LANG_AUDIT.md)
- [std/classified](../spec/STD_CLASSIFIED.md)
- [std/authz](../spec/STD_AUTHZ.md)
