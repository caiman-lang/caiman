# SOCKETS_PART2_DESIGN: name resolution, IPv6, UDP and a deadline on every wait

Status: draft
Area: runtime
Covers: runtime/rt_net.h, runtime/os/linux/io.h, runtime/os/portable/io.h, prototype/src/types.rs, prototype/src/cgen.rs, prototype/src/interp.rs, docs/spec/STD_BUILTINS.md

**Date:** 2026-10-30. **Supersedes:** none. Written by goal writer W4 (docs/plans/V1_GOAL_COVERAGE.md section 4.3, row T5) for goal 331. DECISIONS.md wins any conflict. Nothing here is a decision yet: lane 331 records the choices as DECISIONS 117.331 after its checks. Unverified claims are marked.

## 1. What exists on main (found by name)

- TCP only. `tcp_listen(port)` and `tcp_connect(port)` are loopback; `tcp_listen_at(host, port)` and `tcp_connect_to(host, port)` (lane 303, DECISIONS 117.303, STD_BUILTINS R-IO-8) take **dotted-quad IPv4 text only**: `rt_ip4_of` in runtime/rt_net.h accepts 7 to 15 bytes and calls `rt_os_ip4_parse` (`inet_pton(AF_INET)`), and runtime/os/{linux,portable}/io.h build a `struct sockaddr_in`. `"localhost"` and any IPv6 text are `Err(IoError)`.
- One deadline mechanism. `net_deadline(ms)` (lane 135 N4, DECISIONS 114.135) sets `dl_ms_next` of the calling riverflow; the next wait that goes through `rt_suspend_fd` (accept, connect, read, write, sendfile, `stdin_read`) honours it, `rt_dl_expire` queues the timed-out task, and the retried call returns `Err(IoError)` through `rt_net_timed_out`. A call that does not wait leaves the value set for the next wait (documented in the rt_net.h header comment).
- The interpreter has no sockets: `Interp::socket_unsupported` returns `Err(IoError)` and writes the trace line `host I/O needs the C backend`. Argument checks still run first, so both engines reject bad arguments alike.
- Host types are opaque names (`Listener`, `Conn`) made in prototype/src/types.rs (`host("Listener")`), mir_hir.rs (`k.io_listener`, `k.io_conn`) and cgen.rs (`listener()`, `conn()`); each builtin is listed in checker.rs (effects), types.rs (signature), cgen.rs (C call and result type), interp.rs, mir_lower.rs (`suspend_kind`) and allocs.rs (lane 303 had to touch the last two as well).
- There is no thread besides the scheduler's. FFI stage F3 (goal lanes/queue/316-ffi-f3-blocking-pool.md, not merged when this note was written) adds a bounded OS thread pool: `@foreign(lib: X, reason: "..", blocking: true, deadline: N)` where N is an integer literal of milliseconds, parameters are scalars and at most one `unique Bytes`, and the result is `Result[IoError, T]` or, with a buffer, a `unique type R { status: S, buf: Bytes }`. The riverflow suspends on a pipe through `rt_suspend_fd`, so the deadline and the cancellation rule (R-CAN-3) come with it.
- Laptop facts (probe 2026-10-30): `/proc/net/if_inet6` lists `::1` on `lo` and `disable_ipv6` is 0, so IPv6 loopback tests can run here. `nsswitch.conf` puts `resolve` (systemd-resolved) before `files` and `dns`. Both are host facts, not guarantees.

## 2. Name lookup: four ways, one recommendation

| Option | Cost | Problem |
|---|---|---|
| A. `getaddrinfo` called directly in the runtime | one shim, no pool | the call stalls the one scheduler thread for its whole duration (seconds when a resolver is down); no deadline; every riverflow stops. Rejected for a server runtime. |
| **B. `getaddrinfo` in a C shim run as an F3 blocking foreign call** | the shim (about 40 lines of C), a small package, F3 | depends on F3 being merged; the deadline is a literal per declaration, not per call; a hung lookup keeps its pool thread until C returns (orphan path of F3 D5). |
| C. A stub resolver written in Caiman (UDP to the servers in `/etc/resolv.conf`, TCP fallback) | no C, no pool, no foreign call | needs UDP and a CSPRNG first (transaction ids, B-982); the DNS wire format with compression pointers is a classic parser-security surface; it ignores `nsswitch.conf`, `/etc/hosts` rules, mDNS, search domains and `ndots` unless re-implemented; on this laptop the only server is the systemd-resolved stub. A later option, not v1. |
| D. Literals and `/etc/hosts` only | tiny | not DNS; the HTTP client needs real names (B-372 reopen trigger). |

**Recommendation: B.** It is the smallest design that never stalls the scheduler, gets a deadline and cancellation rule from F3 without new runtime code, and keeps the OS's lookup rules (hosts file, search domains, resolved, mDNS) that users expect. Trade-off accepted: lane 331 waits for lane 316 (and so for 315), and `getaddrinfo` runs on a pool thread that cannot be interrupted, so a resolver outage ties up pool threads: the pool has 4 threads and a queue of 64 by default (F3 D3), more lookups than that are refused at once with `Err`, which is the right failure. Option C stays the escape if the pool proves too small (reversal trigger below).

Shape of B (names are the lane's to confirm against the merged F3):

- A nested package `std/resolve/` in the shape of lane 317's `std/crypto/` (own caiman.toml with `[foreign.Resolve]`, `resolve.cm`, `cm_resolve.c`), so a program that does not import it carries no foreign link and no pool (F3 D8: a program with no blocking function has byte-identical C).
- The shim `cm_resolve(uint8_t *p, size_t n)`: the buffer holds the host name (n bytes, no NUL); it copies it to a stack buffer with a terminating NUL, calls `getaddrinfo` with `AI_ADDRCONFIG` off, `SOCK_STREAM`, `AF_UNSPEC`, port NULL, takes the first IPv4 or IPv6 result (a flag picks the order), writes its text with `inet_ntop` over the buffer, calls `freeaddrinfo`, and returns the family (4 or 6) or a negative status. It allocates nothing that outlives the call and keeps no global state. The Caiman wrapper copies the name into a `unique Bytes`, calls the blocking function, and returns `Result[ResolveError, Str]` with `ResolveError` an enum with an `Error` impl (NotFound, Timeout, Failed). A name that is already a numeric address is answered by the wrapper without a pool call (a parse with the same rules as `tcp_connect_to`).
- Interpreter: no sockets, so the same rule as lane 303: the wrapper returns `Err(ResolveError::Failed)` with the trace line, not a partial table of names. Reason: a resolver that answers `localhost` in one engine and fails in the other makes the engines disagree on a host fact.
- Deadline: one literal in the declaration (recommended 5000 ms). A per-call deadline needs a change in F3 (FINDING, not designed here).
- Tests never send a query to a server outside the host: they resolve `localhost` and numeric text only; the shim's mapping of statuses is a C unit test with `getaddrinfo` replaced by a stub through a function pointer in the test build (`runtime/tests/` style).

## 3. IPv6

- No new builtin names. `tcp_listen_at`, `tcp_connect_to` and the new UDP calls accept IPv6 text (`"::1"`, `"::"`, `"2001:db8::1"`) as well as dotted-quad. The family is the family of the parsed text (`inet_pton(AF_INET6)`); the platform layer gets `rt_os_ip6_parse` and `sockaddr_in6` code beside the IPv4 code in both runtime/os/linux/io.h and runtime/os/portable/io.h (the portable file is built by `RT_OS=portable cargo test --test diff_c`, a gate step).
- Text with a port, a zone (`fe80::1%eth0`), brackets or a space is `Err(IoError)`, as for IPv4 (R-IO-8 already rejects a port in the text).
- A listener on `"::"` sets `IPV6_V6ONLY=1`: it accepts IPv6 only, and `"0.0.0.0"` stays IPv4 only. Alternative: dual-stack. Rejected because the default of `net.ipv6.bindv6only` differs between hosts, and a service whose reachable families depend on a sysctl is a surprise; the cost is that a server wanting both opens two listeners.
- This changes a decided item: DECISIONS 117.303 and R-IO-8 say dotted-quad only, and the 117.303 tests that expect `Err` for IPv6 text (prototype/tests/host_net_stdin.rs `c1c_...` and the C unit test `the_address_parse_takes_dotted_quad_only` in runtime/tests/test_net_host.c) must change with a ruling in 117.331. R-IO-8 and R-IO-2 are edited, with the date.

## 4. UDP

Datagrams are not a stream: message boundaries, no partial write, a datagram longer than the buffer is cut. So:

- A new opaque host type `Dgram`, not `Conn`. Reusing `Conn` would let `tcp_read` and `tcp_write` run on a datagram socket and lose boundaries silently. Cost: one more host type in the five tables of section 1 (the pattern of `Listener`).
- Calls, all `Net`; waits also `Suspend`; C backend only; the interpreter returns `Err(IoError)` (section 1):
  - `udp_bind_at(host: Str, port: Int): Result[IoError, Dgram]` (non-blocking socket, `SO_REUSEADDR` off by default).
  - `udp_send_to(d: borrow Dgram, host: Str, port: Int, b: borrow Bytes, off: Int, n: Int): Result[IoError, Int]`: one `sendto`; the whole datagram or `Err`; an `EAGAIN` suspends on write.
  - `udp_recv_from(d: borrow Dgram, b: var Bytes, off: Int, n: Int, from: var Bytes): Result[IoError, Int]`: one `recvfrom` into `b`, the sender's address text into `from` (replacing its contents), and the sender's port from `udp_peer_port(d: borrow Dgram): Int`. A datagram longer than `n` is `Err(IoError)` (`MSG_TRUNC`), never a silently cut message; the bytes of that datagram are lost, and the doc says so.
- A UDP receive loop must set `net_deadline` (a lost datagram is the normal case); the doc says so and the example does.
- Open: whether `udp_peer_port` plus a text `from` is the right pair. Alternative: a `unique type Peer { host: Str, port: Int }` result. The recommendation is the pair, because it allocates nothing per datagram; the lane may choose the struct with a measured reason.
- Not in this lane: multicast, broadcast, `connect` on UDP, ancillary data, the port of a port-0 socket (B-1001; tests pick a free port in the Rust test and write it into the source, as host_c does).

## 5. A deadline on every wait

The audit the lane makes, by test, one program per wait: `tcp_accept`, `tcp_connect` (loopback listener with a full backlog), `tcp_read`, `tcp_write` (a peer that never reads), `tcp_sendfile`, `stdin_read` (an open pipe that stays silent), and the new `udp_recv_from`, `udp_send_to` and the resolver. Each must end with `Err(IoError)` (or `ResolveError::Timeout`) within the deadline plus 150 ms on this loaded laptop (a timing bound labelled so, not a claim of precision). Findings of the audit that are not a missing deadline (for example the stale-deadline hazard of section 1: a deadline set before a call that does not wait still bounds the next, unrelated wait) go to the handoff as FINDING lines; changing that rule is a decision for 114.135's owner, not this lane.

Channel waits (`recv`, `join`) have no deadline: timed waits are the AD2 question (note R3 of docs/plans/V1_GOAL_COVERAGE.md section 4.2, not written yet) and stay out of this design.

## 6. Lane 331 in one paragraph

One lane, size L, host linux, base main after lane 316 is merged: runtime and platform layer (IPv6 parse and sockaddr, UDP socket calls), five compiler tables for `Dgram` and the three UDP names, the `std/resolve/` package, tests (runtime C unit tests under ASan and UBSan, loopback IPv4, IPv6 and UDP programs in C, the deadline table, the interpreter's `Err`), STD_BUILTINS R-IO-9 and the R-IO-2 and R-IO-8 edits, DECISIONS 117.331. Builder Sonnet at high effort, validator Opus at high effort (a new network-facing runtime path and an FFI boundary, DECISIONS 117.25). Rows: B-372 (closed when lookup, IPv6, UDP and the audit are done; its deadline half was lane 135). Kept out: TLS (B-967), HTTP (goal W5), the listener port (B-1001), Windows (B-1002).

## 7. Open points and reversal triggers

- **Reversal triggers.** (1) A measured lookup flood fills the F3 pool and starves other blocking calls: give the resolver its own small pool or move to option C. (2) A real program needs a per-call lookup deadline: F3 grows a deadline argument. (3) The portable platform cannot offer `getaddrinfo` in a pool thread: the resolver is then Linux-only and says so.
- **Unverified.** That `getaddrinfo` is safe on a pool thread under every libc the project targets (glibc yes by its documentation; musl and Windows not checked). That 5000 ms is a good default.
- **Not decided here.** Happy-eyeballs ordering, a lookup cache, SRV and MX records, DNS over TLS.
