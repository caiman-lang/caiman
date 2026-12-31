# Trusted libraries and primary audience (draft)

Status: current
Area: design
Covers: docs/design/ARCHITECTURE.md, prototype/src/pkg.rs, std

**Status:** elaboration of docs/design/ARCHITECTURE.md §12, items 4 and 5. Items 1 to 3 are accepted (round 9). Items 4 and 5 need owner decisions at the end of each part.

---

# Part 1: The trusted-library list

## 1.1 The problem

Some compile-time facts can't be derived by the compiler. They are claims: someone says "this operation is idempotent", "this type may be logged", or "this effect handler honours fsync". The compiler accepts the claim and builds guarantees on top of it.

A wrong claim breaks a guarantee silently. If a third-party library claims `Idempotent` for an operation that isn't, a retry combinator will duplicate a payment. If it claims `Loggable` for a classified type, personal data reaches the logs. So the question is who may make which claims, and how that is controlled.

## 1.2 Derived facts and claims

| Kind | Examples | Who decides | Trust needed |
|---|---|---|---|
| **Derived** | `Send` (from field types), effects (from the body), ownership modes | Compiler, from the code | None |
| **Claimed** | `Idempotent` on an operation, `Loggable` on a type, an effect handler's contract, a foreign function's signature | The author of the claim | Yes |
| **Absent by default** | `Loggable` (no type has it unless claimed) | Nobody, until claimed | Yes, to add one |

Only claimed facts need the trust model. Derived facts can't be wrong in the way claims can.

## 1.3 Trust levels

Five levels. Each package sits in exactly one.

| Level | Who | What it may claim | How it is granted |
|---|---|---|---|
| **L0 Toolchain** | Compiler and runtime | Everything the runtime needs, including effect handlers | Shipped with the release |
| **L1 Standard library** | `sync`, `scope`, `time`, `net`, `disk`, `retry`, and the rest | Claims on its own types and operations, and the conformance contracts for effect handlers | Reviewed and shipped with the toolchain |
| **L2 Project** | The application's own packages | Any claim on types and operations in the project | Automatic: it's the project's own code |
| **L3 Trusted dependencies** | External packages the project lists | Only the claims listed for that package in the project manifest | Explicit entry in the manifest, with review |
| **L4 Other dependencies** | Everything else | Derived facts only. No claims on any core marker, no effect handlers for production, no foreign declarations | Default. Nothing to do. |

**Default for unknown code: no claims.** A dependency starts at L4 and gains rights only through a manifest entry.

**Why L2 is automatic.** The project owner is responsible for the project's own code. Asking them to trust their own claims adds ceremony and no safety.

## 1.4 The manifest entry

Illustrative, not final syntax:

```
trusted acme-kafka-codec 1.4.2 {
  hash:    sha256:…                  # vendored source, pinned
  claims:  [Idempotent]              # the only claims this package may make
  scope:   [acme.codec.*]            # the only types and operations it may claim on
  reason:  "Wire codec; idempotency of produce confirmed in review 2026-10-02"
  owner:   "[team]"
  review:  2026-10-02
}
```

The required fields are the hash, the claim list, the scope, the reason, an owner, and a review date. A missing field is a build error.

## 1.5 Rules

1. **Claims need a reason string.** Every claim site carries a short reason. This extends the Level 2 rule in docs/design/CONTROL_LEVELS.md to claims, because a claim is a trust decision.
2. **Trust is per marker and per scope.** Being trusted for `Idempotent` doesn't make a package trusted for `Loggable`.
3. **Trust doesn't transit.** If a trusted package depends on an untrusted one, the untrusted one still can't claim anything. The compiler checks each claim site against the package that writes it.
4. **Vendored, pinned, no network at build.** Trusted packages are source in the repository with a pinned hash. This keeps the no-download rule, and it lets the audit read the exact code.
5. **No automatic upgrades.** A version change needs a new review. The manifest entry is the record.
6. **Revocation is a deletion.** Removing an entry makes every claim site fail the build, which forces a fix. The audit history keeps the old entry.

## 1.6 Enforcement and evidence

- **Compiler:** a claim from a package not listed for that marker and scope is a compile error with a stable code.
- **Audit (`lang audit`):** lists every claim with its package, marker, type, location, and reason, and counts claims per package.
- **Claim tests:** every claim should ship with a test. For `Idempotent`, the simulator can run the operation twice under fault injection and check the effect. The standard library provides this harness. For effect handlers, the standard library provides conformance suites: for example, Disk must honour fsync ordering, and Net must honour deadlines. The audit flags any claim without a test.

## 1.7 Governance

- **Who approves an entry:** the project's security or compliance owner, plus one engineer who has read the claimed code.
- **Review checklist:**
  - every claim site read
  - claim tests exist and pass
  - no `unsafe` or foreign declarations unless listed
  - licence compatible
  - maintenance status known (an unmaintained package is a risk)
  - dependencies of the package are checked
- **Organisation policy:** the environment settings from the compliance design (warn, error, or allow) apply here too. For example, production may require every claim to have a test.

## 1.8 Residual risks

1. **A reviewed claim can still be wrong.** Review is human work. The claim test reduces the risk but can't prove the claim.
2. **The foreign boundary is outside the trust model.** A trusted package with foreign code can crash the process or corrupt memory. Foreign declarations are listed separately and reviewed more strictly.
3. **Small trust lists can become rubber stamps.** If approval becomes routine, the list stops meaning anything. The audit's per-package counts should make growth visible.
4. **Stdlib claims are our responsibility.** L1 is the most trusted level, so bugs in our own claims have the largest blast radius. They need the strictest tests.

## 1.9 Decision for the owner (item 4)

Confirm:
- the five levels, with L4 as the default for unknown code
- claims need reason strings, and trust is per marker and per scope
- trusted dependencies are vendored and pinned, with no automatic upgrades
- the approval roles and checklist

---
