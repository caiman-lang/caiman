# Failure model (draft)

Status: unclear
Area: design
Covers: runtime, broker/broker.cm, prototype/src/types.rs

**Status:** draft for owner review, 2026-10-10. Part of decision round 4 (item 5: errors are a must, and we must think about what can go wrong).

**Principle:** every way the system can fail gets a category, a representation, an owner who handles it, and a default policy. A failure with no category is a design gap.

## Core rules

1. **Errors are values, not exceptions.** Recoverable failures are `Result[E, T]`, error type first (decided in round 5 item 9; superseded the earlier `Result[T, E]`; DECISIONS.md 12.5 item 1, 13.6). The language has no hidden throw.
2. **Panics are for bugs only.** A panic means a broken invariant. It ends the current riverflow, and the supervisor decides what happens next.
3. **Every error carries three fields:** a stable code (for tooling and logs), a *retryable* flag (for retry budgets), and a *personal-data* flag (for redaction).
4. **Ignoring a `Result` is a compile error** (must-use). Discarding one must be written explicitly, and the audit tool lists those sites.
5. **Fail closed for compliance; fail stop for corrupted data; never fail open by default.** A fail-open choice must be written in the signature and approved.
6. **Each category has a simulator test** that injects the failure. Fault injection in staging comes later (backlog).

## Failure categories

| # | Category | Example | Representation | Who handles it | Default policy |
|---|---|---|---|---|---|
| 1 | Expected domain error | Invalid input, record not found | `Result`, typed enum | The caller | Return it. Never log the payload (redaction). |
| 2 | Transient external failure | Timeout, connection reset, broker leader change | `Result`, retryable | Retry combinator | Retry with budget and jitter, only if the operation is idempotent. |
| 3 | Permanent external failure | Auth denied, malformed remote response | `Result`, not retryable | The caller, or a circuit breaker | Propagate or map. Count toward breaker opening. |
| 4 | Deadline exceeded | Operation took longer than its deadline | `Result`, `Timeout` case | The scope that set the deadline | Cancel the work and clean up. Deadline comes from `Context`. |
| 5 | Cancellation | Parent scope stopped, client disconnected | Not an error. A signal. | Structured scope | Children stop at their next cancellation point. Resources are released, because reference counts release deterministically. |
| 6 | Resource exhaustion | Mailbox full, file descriptors used up, out of memory | `Result` or the channel's declared overflow policy | Declared per channel or capacity | Overflow policy is explicit: block, drop newest, drop oldest, or reject. Out of memory is a bug path (panic), not a silent slowdown. |
| 7 | Disk full | Log segment cannot grow | `Result`, kind `Storage` | The broker's write path | Stop accepting writes for that partition. Keep serving reads. Alert. |
| 8 | Bug or broken invariant | Index out of range, checked overflow, failed assert | Panic | Supervisor | End the riverflow. Restart within the supervisor's intensity limit. If the limit is exceeded, the parent fails. |
| 9 | Panic during cleanup | A release step panics while cleaning up | Panic (nested) | Runtime | End that riverflow only, and report the fault. The shard keeps running. |
| 10 | Data corruption | Checksum mismatch in a log segment | `Result`, kind `Corrupt` | Storage layer | Fail stop for that partition. Never skip records silently. Offer a repair tool. |
| 11 | Torn write after crash | Power loss in the middle of a write | Detected on recovery through checksums | Recovery on startup | Truncate only a torn tail that lies beyond the last synced offset, and report it. Corruption anywhere before the last synced offset is row 10 (fail stop). Durability follows the fsync policy for each platform. |
| 11a | fsync fails | fsync returns an I/O error | `Result`, kind `Storage`, **never retryable** | Storage layer | Fail stop for the partition. Do not retry fsync: after a failed fsync the kernel may have marked the dirty pages clean, so a retry can report success for lost data. Reopen and recover from what is on disk. |
| 12 | Node or process loss | Machine dies | Supervision sees only local failures in version 1 | Orchestration, then recovery | Restart. Replay the log from the last checkpoint. Cross-node failover waits for replication (Phase 7). |
| 13 | Partial multi-step failure | Log append succeeds, index update fails | `Result` at each step | The operation's author | Each multi-step operation must be idempotent or declare its compensation. Sagas are backlog. |
| 14 | Compliance check fails | Audit log cannot be written, override expired, decryption key unavailable | `Result`, kind `Policy` | Policy layer | Fail closed. Reject the sensitive access. Never serve plaintext as a fallback. |
| 15 | Platform capability missing | io_uring unavailable, IOCP not present | Startup error | Runtime, at startup | Fail at startup with a clear message. Choose the backend explicitly, never silently. |
| 16 | Foreign code crashes | C library segfaults | Process-level crash | Not contained in version 1 | **Open risk.** See below. |
| 17 | Overload | Clients send faster than the broker can handle | Admission control rejects with `Overloaded` | Load-shedding combinator | Reject early, and tell the client to back off. Never queue without a bound. |
| 18 | Build and tooling errors | Type error, semver break, classification leak | Compile-time diagnostic with a stable code | Developer | Compile error. The code is stable for machine-readable tools. |

## What we must decide next

- **Foreign code crashes (16).** Options:
  - A. Accept it in version 1, and document it. Simplest. A crash takes the process.
  - B. Run foreign code in a supervised worker process. Contained, but costs IPC latency and adds operational complexity.
  - C. Load it in-process, and mark it as untrusted in the audit. Same as A, with an explicit list.
  - **Recommendation:** C for version 1, and B as a backlog item for any foreign library that handles personal data.
- **Overload behavior (17).** Admission control needs `slo` and `capacity` (backlog). Version 1 needs at least the `Overloaded` case and the bounded-channel rule.
- **Fail-closed audit writes (14).** An audit failure rejecting the request will cause outages. Confirm this trade-off for each sensitive operation, or let the operation declare its own policy.

## Why this matters for the design

- The retryable and personal-data flags are carried by every error. They are cheap to add now, and retrofitting them would change every signature. This is a seam.
- The categories above map to tests in the simulator, so the failure model is checked, not just written.
- It also gives the team a checklist: for any new feature, which categories apply, and what the default policy is.
