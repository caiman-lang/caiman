# Distributed actor mesh and reactor scale: descriptor table, default reactors, std/sse, std/dns, SIGTERM drain, std/postgres, std/lease and std/actor_mesh

Status: draft
Area: runtime
Covers: runtime/rt_reactor.h, runtime/rt_file.h, runtime/rt_net.h, runtime/rt_main.h, runtime/os/linux/reactor.h, runtime/os/linux/io.h, runtime/os/macos/index.h, std/tls/tls.cm, std/tls/cm_tls.c, std/crypto/crypto.cm, std/http.cm, std/httpnet.cm, std/sqlite/sqlite.cm

**Date:** 2026-12-28. **Supersedes:** none. **Base:** `047fcdbde` (origin/main). **Companion documents:** `docs/design/CAIMAN_BROKER_S1_REPLICATED_LOG_SPEC.md` (the replicated log this mesh writes to) and `docs/design/DISTRIBUTED_ACTOR_MESH_AND_REACTOR_SCALE_SPEC.md` (the product that uses both, the harness, and the full list of open decisions O1 to O14). **Items:** the new draft items B-2398 to B-2400, B-2408 to B-2431 and B-2417 to B-2429 (section 13), reusing T0-03, T0-04, T0-06, B-2136, B-1788, B-1403, B-1809, B-596, B-974, B-372, B-1048, B-1050, B-2342, B-2348 and B-1027.

This is a design. None of the packages or runtime changes below exist yet. Facts about today's code name a `file:line` on the base commit. Facts about the integration train `origin/train/tw22-tw27` (head `57ade00bc`) say "train"; the train merged into main as PR #85 (`ca94ac810`) after this audit, so those facts now hold on main too. Every performance number is a budget or a pre-registered prediction, never a result. Claims follow DECISIONS 62.3 and 73.1. "C via gcc -O2" is what any later measurement runs.

## Glossary for the owner

- **Descriptor (fd):** the number the operating system gives a program for an open socket or file.
- **Reactor:** the part of the runtime that waits until sockets are ready and wakes the riverflow that waits on each one. On Linux it uses `epoll`, on macOS `kqueue`. Both cost the same whatever the number of sockets. `poll(2)` is the old way: it costs time in proportion to the number of sockets.
- **Listen backlog:** how many finished TCP handshakes the kernel queues for a listener before the program accepts them. Too small a queue drops connections in a burst.
- **SSE (Server-Sent Events):** one long HTTP response that the server keeps open and writes small `data:` lines into. Browsers reconnect by themselves and send the last event id they saw.
- **Fan-out:** writing the same message to many clients.
- **Slow consumer:** a client that reads more slowly than the server writes.
- **mTLS (mutual TLS):** TLS in which both ends present certificates, so each side knows who the other is.
- **Lease:** a right to act as the single owner of something until a deadline. It must be renewed before the deadline.
- **Epoch (fencing token):** a number that grows by one every time ownership changes hands. Storage refuses writes that carry an older epoch, so a stale owner (a "zombie") cannot corrupt state.
- **Quorum:** a majority. With 3 voters it is any 2.
- **Actor:** one riverflow that owns some state alone and receives commands through a mailbox channel. Here, one actor per venue section.
- **Single writer:** only one actor in the whole cluster may change a given piece of state at a time.
- **FFI F2:** Caiman's foreign-function stage that wraps a C pointer in a `resource type` handle which is closed exactly once (docs/design/FFI_DESIGN.md:206-229).
- **CAP 2-vs-1 partition:** a network split where two of the three nodes can talk to each other and the third is cut off.

## 1. Scope, non-goals, claims discipline

**In scope.** These are the runtime and standard library foundations that a multi-pod service needs and Caiman lacks on the base commit:

1. A descriptor table without the 16,384 cliff.
2. epoll and kqueue as the default reactors, with deadlines that cost O(log n).
3. A sane listen backlog by default (invisible to `.cm`), and IPv6 through B-372.
4. A std-internal wait on a foreign descriptor.
5. A SIGTERM drain that the program can see.
6. `std/sse`, `std/dns`, a pooled HTTPS client, and mTLS on TCP.
7. `std/postgres` over libpq F2 with epoch fencing.
8. `std/lease`, a general 3-voter lease.
9. `std/actor_mesh`.

**Not in scope.**

- A multi-threaded runtime. B-2376 owns that, gated by DECISIONS 42.1 and 60.5.
- QUIC and HTTP/3.
- Dynamic voter membership.
- Location transparency by default. DECISIONS 78.3d stands: an address that crosses a node is explicit (D27, proposed).
- Any new keyword, contextual word or weakening of G1 to G8.

**Language budget.** +0 keywords, +0 contextual words, +0 effects, +0 weakening of G1 to G8. New error codes appear only where a lane adds a diagnostic, each with a compile-fail example (AGENTS.md "Definition of done"). Everything here is a library or a runtime builtin. Actors stay a library (DECISIONS.md:286-293).

**Claims.** The only allowed comparative statements are those the measured intervals support. Footprint, tail latency and startup are where an advantage must show (docs/design/DATA_INFRA_VISION.md:98). Nothing here claims a speed advantage over Rust, Kafka, Akka or Orleans.

### 1.1 The surface rule (owner correction, 2026-12-28; DECISIONS 117.335, docs/design/SIMPLICITY_DOCTRINE.md section 6)

1. **No optimisation adds anything to the language surface.** That means no keyword, contextual word, ownership mode, `unsafe`, kernel flag or socket option in `.cm` code. Principle (4) of the doctrine applies: safety rules stay and their surface shrinks, through defaults (docs/design/SIMPLICITY_DOCTRINE.md:87).
2. **A low-level gain is either invisible or ordinary.**
   - Invisible: inside `runtime/` or `std/`, with a sane default.
   - Ordinary: an algorithm written in plain Caiman, such as the bitboards of the actor-mesh specification.
3. **A primitive that std needs but programs must not call is a restricted intrinsic.** It uses the existing mechanism: a `__` name listed in `RESTRICTED_INTRINSICS` (prototype/src/pkg.rs:725) and allowed in exactly one std file. Everywhere else it is E1501 (docs/spec/ERROR_CODES.md:111; precedent `__cls_unwrap`, docs/spec/STD_CLASSIFIED.md:24). This adds +0 error codes and +0 keywords.
4. **The std/tls boundary of DECISIONS 117.335 is intact.** OpenSSL never touches a file descriptor. It works only on the memory BIOs that Caiman pumps with `tcp_read`/`tcp_write` (std/tls/tls.cm:1-6), so the single scheduler, `net_deadline` and cancellation keep working. `SSL_MODE_RELEASE_BUFFERS` and 1-RTT PSK resumption (section 7a) qualify, because they act on memory BIOs and session state only. Kernel TLS does not, and it is rejected (section 7a.3).
5. **Run-time environment switches are not language surface.** Examples are `CAIMAN_EPOLL=0` and `CAIMAN_IOURING=1`. They are deployment escape hatches read by the runtime, invisible to `.cm`, and their defaults are the safe path.

What this changed in this design:

| Item | Change |
|---|---|
| B-2425 (kTLS spike) | rejected and removed from the stream. Relay refuses draft to abandoned for an agent, so the planner or owner closes it |
| B-2406 | `tcp_listen_opts` with `SO_REUSEPORT` and a backlog argument is dropped. The backlog default rises inside the runtime, and `fd_wait`/`fd_forget` become restricted intrinsics of `std/postgres` |
| B-2426 | the `tcp_writev`/`file_writev` builtins become ordinary std functions (`io_tcp_write_parts`, `io_file_write_parts`) over restricted intrinsics |
| Application layer | uses `?` and helper functions, not `try { }`, which is on the v1 cut list (SIMPLICITY_DOCTRINE.md:91) |

## 2. Audit of the base commit (`file:line`)

| # | Fact | Where |
|---|---|---|
| A1 | `#define RT_MAXFD 16384`. The tables `rt_fd_task`, `rt_ep_mode`, `rt_short_fd` and `rt_fd_gen` are static arrays of that size. | runtime/rt_reactor.h:11, :21-23, :52 |
| A2 | A descriptor at or above `RT_MAXFD` sets `poll_only` and increments `rt_npollonly`. While that count is non-zero, **every** wait of the scheduler takes the `poll(2)` branch: it builds two arrays and scans every task. The cost is about 14x per request, 0.76 ms per request at 5,000 connections. | runtime/rt_file.h:41-70; runtime/rt_reactor.h:207; broker/NOT_IMPLEMENTED.md:62-67; B-1402 |
| A3 | epoll is used only when `CAIMAN_EPOLL=1` is set. Otherwise the one-shot `poll(2)` wait is used. | runtime/rt_reactor.h:12-16, :134-145 |
| A4 | macOS uses the portable reactor: `rt_os_rx_open` returns -1, so the wait is always `poll(2)`. kqueue is planned in B-2136 and T0-04. | runtime/os/macos/index.h:5; runtime/os/portable/reactor.h:5 |
| A5 | Deadlines are found by a scan of **all** tasks on every wait that has one (`rt_dl_wait_ms`, `rt_dl_expire`): O(tasks) per wait. | runtime/rt_reactor.h:154-189 |
| A6 | A listener has `SO_REUSEADDR`, a backlog of 128, and IPv4 only. `tcp_listen` binds 127.0.0.1. `tcp_listen_at` takes dotted-quad text. `SO_REUSEPORT` gets 0 hits in runtime/, std/ and prototype/src. | runtime/os/linux/io.h:179-215; runtime/rt_net.h:29-60; docs/spec/STD_BUILTINS.md:188 |
| A7 | SIGTERM calls the handler `rt_on_sigterm`. A plain build exits at once with status 0. An ASan build defers the exit to a safe point for the leak check (B-1147, lane 393, lane 461). The program cannot see the signal. | runtime/rt_main.h:160-230, :301; runtime/os/linux/sys.h:188 |
| A8 | The runtime runs every riverflow on one OS thread. Shared mutable state is channels only in v1. | docs/design/SHARED_STATE_DESIGN.md:11, :15; DECISIONS 116.252 |
| A9 | Multi-shard is gated by an experiment. Its reject criterion (CPU per request under about 90 us) was met at 44 us, so the default is not to build it now. DECISIONS 42.2(5) already sketches SIGTERM as `signalfd` with a 2 s root-scope cancel. | DECISIONS 42.1, 42.2, 60.5 |
| A10 | `std/crypto` has `hmac_sha256` and the constant-time `ct_equal`, which uses `CRYPTO_memcmp` and refuses different lengths at once. There is no fused verify function. | std/crypto/crypto.cm:38, :55-57; std/crypto/cm_crypto.c:51-55 |
| A11 | `std/tls` uses memory BIOs pumped by Caiman's own `tcp_read`/`tcp_write`, so the reactor and deadlines apply. The server context never sets `SSL_VERIFY_PEER`: no mTLS. There is no ALPN. Tickets and the session cache are off. There are 8 contexts. | std/tls/tls.cm:1-6, :69-112; std/tls/cm_tls.c:74-112; docs/spec/STD_TLS.md:34, :51, :92 |
| A12 | The train's `std/uds_tls` has mTLS 1.3 and ALPN `h2`, but over AF_UNIX only. Its waits are `yield()` plus a 1 ms foreign pause after 8 spins (`uds_wait_step`), and that pause stalls the scheduler thread. It is a template for the certificate code, not for the wait. | train: std/uds_tls/uds_tls.cm:1-17, :103-112, :134-146 |
| A13 | `std/http` supports HTTP/1.1 keep-alive and chunked writes (`http_w_chunk`). `std/httpnet`'s `hn_respond` always writes `Content-Length` and refuses a caller `Transfer-Encoding` (-6). So SSE today means writing chunks by hand with `hn_write_all`. | std/http.cm:1632-1637, :1902-1919; std/httpnet.cm:94, :228-236 |
| A14 | No DNS, no IPv6, no SRV: `getaddrinfo` and `AF_INET6` get 0 hits outside the TLS shim. B-372 (lane 331) plans IPv6, UDP and `std/resolve` (getaddrinfo on the F3 pool, which gives A and AAAA but not SRV). | runtime/rt_net.h:41-49; lanes/queue/331-sockets-part2-ipv6-udp-name-lookup-deadline-audit.md:7 |
| A15 | std/h2 has the frame codec, HPACK, Huffman, and the stream FSM with flow control. It has no socket driver and no server API. That driver is B-2348. | std/h2/frame.cm:89-375; std/h2/fsm.cm:172-507 |
| A16 | `docs/design/SQL_CLIENT_DESIGN.md` (current) recommends the **wire route** for Postgres. Its reversal trigger: "a deployment needs ... TLS client certificates, or the owner supplies libpq and a Caiman wait on a foreign descriptor exists". | docs/design/SQL_CLIENT_DESIGN.md:76-84 |
| A17 | F2 handles never live in a struct field, are not Send, and are closed exactly once. Calls run on the scheduler thread. | docs/design/FFI_DESIGN.md:210-226; std/sqlite/sqlite.cm:6 |
| A18 | The CSPARK lease is the template for leases: 3 voters, quorum 2, TTL 10 s, renew 3 s, rho 0.01, delta 500 ms, self-fencing at `t_send(Accept) + TTL x (1 - rho) - delta`. It is single-decree Paxos with ballots equal to epochs. No lease, epoch or fencing code exists in std. | docs/design/CSPARK_PROTOCOL_AND_ENGINE_SPEC.md:34, :200-231 |
| A19 | The train adds `std/apm` (W3C `traceparent`, spans) and `std/grpc_ipc` (gRPC framing, proto3 codec, `traceparent` in call metadata). | train: std/apm/apm.cm:1-3, :275; std/grpc_ipc/grpc_wire.cm:207-218 |
| A20 | There is no sleep or timer builtin. Deadlines exist only on socket waits (`net_deadline`). B-596 is the timer primitive. | docs/spec/STD_BUILTINS.md:186; relay-protocol/work/B-596/SPEC.md |

Contradictions recorded, not resolved here:

- **C1.** A16 against the owner's request for libpq. See O2.
- **C2.** The request names B-614 as "epoll by default". In Relay, B-614 is the parameter-mode default (DECISIONS 118.71). epoll by default is the new item B-2405. See O14.

## 3. Axis A.1: a descriptor table without the cliff (B-2398)

**Problem.** A gateway pod with 30,000 SSE clients and an HTTP/1.1 upstream from the ingress holds about 30,000 to 60,000 descriptors. Past 16,384, A2 moves the whole scheduler to `poll(2)`. That is O(connections) per wait, about 14x the cost per request.

**Design.** The four static arrays become one paged table.

- `rt_fdpage` is 4,096 entries of `{ int32 task; uint32 gen; uint8 ep_mode; uint8 short_fd; }`. That is 12 bytes, padded, per entry, so 48 KiB per page.
- A top-level array of page pointers is sized at start from `getrlimit(RLIMIT_NOFILE)`. The soft limit is raised to the hard limit when the hard limit is at most 2^20, and the cap is 2^20 descriptors.
- A page is allocated with `rt_alloc` on the first open of a number inside it and is never freed. That keeps the generation rule of lane 487/491: a count survives reuse.
- `rt_big_gen` (runtime/rt_reactor.h:63-115) remains only for numbers above the cap, which the kernel cannot hand out once the limit is set. It becomes dead code on Linux and macOS and stays for portable builds.

**Rules.**

1. No descriptor below the cap is ever `poll_only`. `rt_npollonly` counts only descriptors that epoll or kqueue refuse (B-1003), and B-1403 adds a counter and a trace line for those.
2. Handle encoding is unchanged: `gen << 32 | fd` (runtime/rt_reactor.h:116-131).
3. Lookups are `page[fd >> 12][fd & 4095]`: two loads instead of one. The hot entries `rt_h_fd` and `rt_suspend_fd` keep `alloc=no`.

**Memory budget (prediction P-A1).** 300,000 live descriptors need 74 pages, about 3.5 MiB. The worst case of 2^20 numbers is 12 MiB, reached only if the program opens them. Today the bss is about 160 KiB.

**Tests.**

- A test opens 70,000 socketpairs under `ulimit -n 200000`. It checks that `rt_npollonly == 0` and that wakeups are counted by the epoll or kqueue branch. Then it closes them and checks that stale handles are refused.
- Runtime C tests run on both tier-1 OSes.

**Reversal trigger.** The instruction count per wake at 1,000 descriptors rises by more than 3% against the base commit (two loads instead of one). If so, keep the first page inline as a static array.

**Dependencies.** T0-06 (the P3 cutover to `os.h` touches the same files) and B-1809 (the `rt_big_gen` cluster bound).

## 4. Axis A.1 and A.2: default reactors, O(log n) deadlines, and multi-core accept

### 4.1 epoll and kqueue by default (B-2405)

- On Linux, `rt_ep_on` (runtime/rt_reactor.h:135) turns on unless `CAIMAN_EPOLL=0`. The variable stays as an escape hatch. On macOS the kqueue backend of T0-04 and B-2136 is the default in the same way.
- The parity rule (AGENTS.md "Platform tiers") applies: the flip lands for every tier-1 back end in one train, or the missing platform refuses with a stated error and a test.
- B-1788 must land first. Today, with epoll, a riverflow that waits on a descriptor another riverflow closes is never woken. Turning epoll on by default without that fix turns a C-only edge case into a default hang.

### 4.2 Deadlines in a heap (B-2405)

A5 scans every task on every wait. 30,000 SSE riverflows with a write deadline would cost a 30,000-step scan per wake.

- A 4-ary min-heap keyed by `wait_deadline_ns` replaces the scans. Each task holds its index in the heap.
- Insert and remove are O(log n). Reading the nearest deadline is O(1). `rt_dl_expire` pops while `top <= now`.
- B-596 (the timer primitive) uses the same heap, so `sleep_ms` and periodic timers cost the same.
- **Prediction P-A2.** The instruction count of `rt_poll_fds` per wake grows by less than 10% from 1,000 to 60,000 waiting riverflows. Today it grows linearly once deadlines exist.

### 4.3 Multi-core per pod and the listen backlog (B-2406)

The runtime is single-threaded (A8), and multi-shard is gated (A9, B-2376).

**Multi-core: one process per pod at 1 vCPU (O1).** The HPA adds pods, and each pod is one failure domain. RSS per pod equals RSS per process. No supervisor written in Caiman is needed: `fork` gets 0 hits outside runtime/tests, and there is no process-spawn builtin.

There is **no `SO_REUSEPORT` and no new listener builtin.** A socket option in `.cm` would break the surface rule (section 1.1), and one process per pod does not need it. More cores inside one process remain the job of B-2376 (multi-shard), behind its own gate.

**Backlog by default, invisible.**

- `rt_os_tcp_listen` and `rt_os_tcp_listen_at` (runtime/os/linux/io.h:181-215, and the macOS and portable copies) replace the fixed `listen(fd, 128)` with `listen(fd, RT_LISTEN_BACKLOG)`.
- `RT_LISTEN_BACKLOG` is 4096. The kernel clamps it to `net.core.somaxconn`, so a host with a lower limit keeps its own.
- The `.cm` signatures of `tcp_listen`/`tcp_listen_at` do not change.
- A burst test (10,000 connects in 100 ms against one listener) shows no `ECONNREFUSED` and no SYN retransmit at the client. The deployment notes ask for `somaxconn >= 4096` on gateway nodes.

**Keep-alive and ephemeral ports.**

- Gateways keep client connections alive (`std/http` keep-alive, A13). Upstream calls to the actor mesh go over a few long-lived multiplexed connections (section 10), so a gateway never opens a socket per request.
- Outbound connections are limited to about 28,000 ephemeral ports per (source IP, destination IP, destination port). The mesh therefore uses at most 4 connections per peer pod, and the load generator spreads over many source IPs (companion actor-mesh specification).

**Accept batching.** `rt_tcp_accept` already loops to `EAGAIN` per wake (runtime/rt_net.h:67-100).

### 4.5 Write batching: ordinary std functions and an invisible io_uring path (B-2426, B-2429)

The runtime has no vectored write today: `writev`, `sendmsg` and `io_uring` get 0 hits in runtime/. Both levers stay out of the language surface.

**Ordinary std functions** (B-2426):

- `io_tcp_write_parts(c: borrow Conn, parts: borrow Vec[Bytes], deadline_ms: Int): Result[IoErr, Int]`
- `io_file_write_parts(f: borrow File, parts: borrow Vec[Bytes]): Result[IoErr, Int]`

Both live in `std/io.cm`, next to `io_tcp_write_all` (docs/spec/STD_BUILTINS.md:218). To the program they are "write these buffers, in order". Inside, they call the restricted intrinsics `__tcp_writev`/`__file_writev`, which `std/io.cm` alone may call (section 1.1):

- one `writev(2)` per batch of at most `IOV_MAX` (1,024 on Linux) parts;
- a loop on partial writes, as `io_tcp_write_all` does today;
- the same `IoErr` causes and `net_deadline` behaviour as the single-buffer path.

The parts are borrowed for the call and are never mutated during it (G1 by the ordinary borrow rules).

They save copies when a frame is built from pieces that already exist:

- a broker Fetch response (header plus record batches);
- a replication batch;
- a WAL commit group;
- an HTTP/1.1 chunk header, plus a shared event `Bytes`, plus the trailing CRLF on a plaintext connection.

Through TLS they save nothing on the socket, because the shim already produces one ciphertext buffer per record. There, the lever is coalescing several pending events into one `tls_send`: one record, one write.

**io_uring send batching** (B-2429, Linux tier 1 only).

- It is invisible to `.cm`. It is used inside `std/sse`'s fan-out and the runtime's write path only when the run-time switch `CAIMAN_IOURING=1` is set (section 1.1, point 5). It lands after T0-04 makes io_uring an opt-in backend (DECISIONS 118.64).
- A fan-out of N writes is N submission-queue entries and one `io_uring_enter`, instead of N `write(2)` calls. It saves the user/kernel transition per write, not the TCP stack's work.
- macOS and portable keep the per-socket path behind the same internal call. The parity rule holds through an identical fallback.

**Prediction P-A11** (judgement, credence 50%). For 30,000 sends of 64 bytes, io_uring batching cuts CPU per send by 15 to 35% against `write(2)` on Linux arm64 with default mitigations. Coalescing a subscriber's pending events into one write cuts sends per second in proportion to the events coalesced, and it is the larger lever.

**No-regression guard 3 for io_uring.**

- **Opportunistic.** It is probed once per process. `io_uring_setup` failing with `ENOSYS` (old kernel), `EPERM` (the default seccomp profiles of Docker and containerd block it) or `EOPNOTSUPP` sends the process to the epoll path, with a single trace line. A submission that fails at run time falls back to `write(2)` for that send.
- **Identical semantics.** Results, `net_deadline` timeouts and riverflow cancellation behave exactly as on epoll. A cancelled riverflow's in-flight SQE is cancelled (`IORING_OP_ASYNC_CANCEL`), and its buffer is kept alive until the completion arrives (G1).
- **Differential test.** The lane 331 deadline table (B-372) and the fan-out test run under `CAIMAN_IOURING=0` and `=1` and must print the same verdicts.
- **Parity.** macOS and portable never take this path (DECISIONS 118.64).

**Reversal trigger R-A8.** If io_uring saves less than 10% per send in the fan-out benchmark, drop B-2429 and keep only coalescing.

### 4.4 HTTP/2 upstream

HTTP/2 between the ingress and the gateways collapses 30,000 client streams onto a handful of sockets. It needs the h2 driver B-2348 and ALPN B-2342. It is an optimisation, not a prerequisite, because B-2398 removes the descriptor cliff for HTTP/1.1 upstreams. SSE over h2 is B-2418.

## 5. Axis A.3: `std/sse` (B-2399, B-2418)

### 5.1 Wire format and codec (`std/sse/sse.cm`)

`sse_event_encode(out: var Bytes, id: Int, event: borrow Bytes, data: borrow Bytes): Result[SseError, Int]` writes the UTF-8 text format:

- an `id:` line,
- an `event:` line,
- one `data:` line per line of `data`,
- a blank line.

Newlines inside `data` are split into several `data:` lines. A CR or a NUL in `event` is refused.

`sse_retry_encode` writes `retry: <ms>`. `sse_comment` writes the keep-alive line `:\n`.

An event is encoded **once**, into one `Bytes`, and shared by every subscriber. The runtime's reference count makes the share zero-copy (G1). Encoding allocates one buffer per event, not per subscriber.

### 5.2 Hub (`std/sse/hub.cm`)

There is one hub riverflow per topic, for example `queue-cursor:<event>`. Each subscriber has a 16-slot ring of event references, and the hub sends into a bounded channel per subscriber writer.

**Slow consumers.** A subscriber that has 16 unsent events is *lagging*:

- Its ring is cleared.
- One `event: resync` with the latest snapshot replaces it. Queue positions are monotone, so only the latest value matters.
- After 3 resyncs in 30 s, the connection is closed with a final event. The browser reconnects with `Last-Event-ID`, and the gateway answers from the latest snapshot.

This keeps memory per subscriber bounded by construction: 16 references, 128 B.

Every subscriber writer bounds its write with `net_deadline(write_ms)`. A timed-out write closes the connection (B-1174 lingering close applies).

**HTTP/1.1 path.** The response head is written once with `Content-Type: text/event-stream`, `Cache-Control: no-store` and `Transfer-Encoding: chunked`. Each event then goes out as one `http_w_chunk` plus `hn_write_all`. After the head, the parser window of `http_new` is released, keeping 64 B of state, so an idle subscriber does not hold the 1 KiB to 1 MiB window (std/http.cm:152-157).

### 5.3 HTTP/2 path (B-2418)

One h2 stream carries one subscription. Events are DATA frames. h2 flow control (`h2_window_consume`, std/h2/fsm.cm:377) is the slow-consumer signal: a stream whose window stays at 0 for longer than `write_ms` is reset with `CANCEL`. This depends on B-2348.

### 5.4 Budget (prediction P-A3)

- At most 1.5 KiB of user space per idle subscriber: task record, frames, connection, 64 B parser state, 128 B ring. 30,000 subscribers then need at most 45 MiB, on top of a base under 8 MiB.
- Kernel socket buffers are not RSS but are charged to the pod's memory cgroup. The pod limit must cover about 4 to 8 KiB per idle socket (256 MiB for 30,000). the deployment specification states this in the pod spec.
- A broadcast to 30,000 subscribers costs 30,000 `write(2)` calls. At a judged 2 to 4 us each (credence 60%), that is 60 to 120 ms of CPU per full broadcast. Hence the tiered cadence in the actor-mesh specification.

## 6. Axis A.4: SIGTERM drain, `std/dns`, HTTPS client

### 6.1 Program-visible SIGTERM (B-2412)

**Builtin `term_signal(): Channel[Int]`** (Suspend). It returns a channel that receives one message, the value 15, when SIGTERM arrives. It is created on the first call. Without a call, behaviour is unchanged: exit 0 from the handler, as in A7. Existing programs and `test_sigterm_lsan.c` keep their behaviour.

**Mechanism.**

- On the first call, SIGTERM is blocked on the scheduler thread.
- Linux uses `signalfd`. macOS uses kqueue `EVFILT_SIGNAL`. Portable builds use a self-pipe written by the handler with `write(2)` only, which is async-signal-safe.
- The descriptor is registered with the reactor like any socket. A small runtime riverflow turns readiness into the channel send.
- This is DECISIONS 42.2(5) applied to the single-shard runtime.

**Drain contract.** The program has `drain_ms` to finish: stop accepting, release leases, flush, then exit 0. The runtime arms a guard (the same `rt_os_arm_exit_guard` as runtime/rt_main.h:199) at `drain_ms + 1000`, so a program that never finishes still exits. The default `drain_ms` is 25,000, under Kubernetes' default `terminationGracePeriodSeconds: 30`.

**ASan.** The ASan safe-point path (B-1147) is unchanged when no channel was asked for. When one was, the leak check runs after the drain at the next safe point. Tests: `test_sigterm_lsan.c` gets a case with a channel, run 200 times like the others, on Linux and macOS (B-2122 is the macOS guard caveat).

**Why not a preStop HTTP hook only.** CSPARK used `httpGet /drain` because the signal is invisible (docs/design/CSPARK_PROTOCOL_AND_ENGINE_SPEC.md:230). A hook does not cover `kubectl delete --grace-period`, node drain eviction without the hook, or a plain `docker stop`.

### 6.2 `std/dns` (B-2409)

`std/resolve` (B-372) gives A and AAAA through `getaddrinfo` on the F3 pool. Kubernetes headless services also need SRV and short TTLs. So `std/dns` is a pure-Caiman RFC 1035 codec plus a resolver.

**Codec** (`std/dns/msg.cm`, both engines, fuzzable):

- header, question, and resource records of types A (1), AAAA (28), SRV (33) and CNAME (5);
- name compression with a 128-pointer loop bound;
- labels of at most 63 bytes and names of at most 255.

**Resolver** (`std/dns/resolve.cm`, C engine):

- It reads `/etc/resolv.conf` (`nameserver`, `search`, `ndots`) once.
- It queries over UDP (B-372's `udp_send_to`/`udp_recv_from`) with a random 16-bit id and a random source port, matching both on reply.
- On a truncated reply (TC bit) it retries over TCP.
- Every wait has a deadline (`net_deadline`). The default is 2 attempts of 500 ms per server.

**Cache.** At most 1,024 names. Expiry uses the record TTL clamped to 1 to 300 s. Negative answers are cached for 5 s.

**API.**

- `dns_lookup_a(name: borrow Str, deadline_ms: Int): Result[DnsError, Vec[Str]]`
- `dns_lookup_aaaa`
- `dns_lookup_srv(name, deadline_ms): Result[DnsError, Vec[SrvRecord]]`, where `struct SrvRecord { priority: Int, weight: Int, port: Int, target: Str }`

**Not done:** DNSSEC, DoT/DoH, EDNS beyond a 1,232-byte UDP size, and `/etc/hosts` (that is `std/resolve`'s job).

### 6.3 Pooled HTTPS client (B-2419)

`std/httpsclient` joins B-1048 (HTTPS glue) with `std/dns` and keep-alive.

- A pool holds at most `max_per_host` (default 8) idle TLS connections per (host, port). Each is reused while `http_keep_alive` holds and the idle time is under 60 s.
- Every call takes `deadline_ms`, split across DNS, connect, handshake and response.
- The TLS client verifies by default (A11).

an interactive service uses it for outbound calls to a real acquirer in production. The harness uses plain HTTP to `caiman-pay-sim` inside the cluster.

## 7. mTLS on TCP (B-2410)

This adds to `std/tls` (after B-1050 peer subject and B-2342 ALPN):

- `tls_ctx_server_mtls(cert_path, key_path, client_ca_path): Result[TlsError, Int]`, which sets `SSL_VERIFY_PEER | SSL_VERIFY_FAIL_IF_NO_PEER_CERT`. The flags come from the train's uds_tls shim (A12).
- `tls_ctx_client_mtls(ca_path, cert_path, key_path): Result[TlsError, Int]`.
- `tls_peer_uri_san_into(s: borrow TlsSession, out: var Bytes): Int`, which writes the first `URI` subject alternative name, for example `spiffe://caiman/ns/tickets/sa/actor-shards`.

The mesh authorises a peer by that URI against `std/acl` (A10 in the stdlib audit: the role-to-permission bitmap, std/acl.cm:426).

Session resumption stays off for the mesh: connections are long-lived, so handshakes are rare. The context table grows from 8 to 32 slots, because a pod needs a server and a client context per trust domain.

**Reversal trigger.** Handshake CPU on the scheduler thread exceeds 5% of a core during a scale-up storm. In that case, add F3-pool handshakes or resumption tickets as a separate decision.

## 7a. TLS efficiency for 300,000 public connections (B-2417, B-2424)

The owner's cloud mandate puts an NLB at layer 4 in front of the gateways, with no ALB (actor-mesh specification). Public TLS therefore ends in the Caiman gateways, so `std/tls` must be cheap per idle connection and per reconnect.

Today's shim was built for bounded memory and few connections:

- Tickets and the session cache are off (std/tls/cm_tls.c:82-84, DECISIONS 117.335).
- Each session owns two growable memory BIOs (cm_tls.c:163-164).

**Where idle memory goes.** This must be measured, not assumed:

- An OpenSSL `SSL` keeps a read buffer and a write buffer, each sized for a full record (about 16 KiB plus overhead), for the life of the connection. `SSL_MODE_RELEASE_BUFFERS` changes that.
- A `BIO_s_mem` keeps a `BUF_MEM` that grows to the largest burst and never shrinks.

The owner's figures (about 38 KB per idle session, about 7 KB after release) are **hypotheses (unverified)** until the counter in 7a.1 measures them on this shim.

### 7a.1 TLS profiles: release buffers only where connections idle (B-2417)

`SSL_MODE_RELEASE_BUFFERS` is set **per context profile, never globally** (no-regression guard 1). Freeing and re-allocating two record buffers of about 16 KiB each per record helps 300,000 mostly idle SSE connections. It hurts continuous high-bandwidth streams: gRPC, the std/cspark shuffle (B-2391), broker replication over TLS.

- `enum TlsProfile { HighThroughput, ManyIdle }`, passed to `tls_ctx_server_opts(cert_path, key_path, profile: TlsProfile, tickets: Bool)` and `tls_ctx_client_opts(ca_path, profile: TlsProfile)`.
  - `HighThroughput` is the **default**, and the existing `tls_ctx_server`/`tls_ctx_client` keep it. Record buffers stay allocated for the life of the session, as today (std/tls/cm_tls.c:75-87). The BIOs never shrink.
  - `ManyIdle` sets `SSL_CTX_set_mode(c, SSL_MODE_RELEASE_BUFFERS)` and turns on the **BIO shrink**: after a pump leaves both memory BIOs empty, a BIO whose capacity is above 4 KiB is swapped for a fresh `BIO_s_mem` (`SSL_set0_rbio`/`SSL_set0_wbio`). That costs one free and one allocation, and only after bursts above 4 KiB.
  - The match on the profile is exhaustive (core identity feature 1). Adding a profile is a compile error at every site that does not handle it. The enum adds +0 keywords.
- **Heap byte counter.** At first use, before any other OpenSSL call, the shim installs `CRYPTO_set_mem_functions` and counts live bytes and live blocks. `tls_heap_bytes_live()` and `tls_heap_blocks_live()` join `tls_sessions_live` (tls.cm:112). Every memory claim below then becomes a measured number per session.
- **Comparative benchmark for both profiles** (Definition of done item 2):
  - (a) 10,000 loopback sessions driven to idle: bytes per idle session;
  - (b) one session streaming 1 GiB in 16 KiB records: cycles per byte and allocations per record;
  - (c) 30,000 sessions receiving one 64-byte event each: CPU per write.

  Each is run under both profiles, and the results go into the handoff and the bench baselines.

**Prediction P-A8** (judgement, credence 60%).

- `ManyIdle` cuts idle bytes per server session on OpenSSL 3 from 32 to 45 KiB to 5 to 9 KiB.
- `HighThroughput` keeps 0 extra allocations per record in (b).
- `ManyIdle` costs at most 10% more CPU per write in (c).

**Blocking guard.** `HighThroughput` shows no regression against the base commit in (b), within the ratchet's noise band. `ManyIdle` is never chosen implicitly.

**Reversal trigger R-A6.** If `ManyIdle` costs more than 10% CPU per write in (c), release buffers only after 5 s of idle time per session (`SSL_set_mode`/`SSL_clear_mode`), still inside the `ManyIdle` profile.

### 7a.2 Stateless 1-RTT PSK resumption with shared ticket keys (STEK) (B-2424)

A browser that presses F5, or switches from Wi-Fi to 5G, opens a new TCP connection, usually to another gateway because there are no sticky sessions. A full TLS 1.3 handshake costs one certificate signature plus one key exchange. A resumed handshake with a pre-shared key (PSK) skips the signature.

**No-regression guard 2 (anti-replay and forward secrecy).**

- **0-RTT early data is forbidden.** `SSL_CTX_set_max_early_data(c, 0)` and `SSL_set_max_early_data(s, 0)` are always set, and no exported name or option re-enables it. A test greps the package for `early_data` setters other than the zero ones, as the lane 335 test does for verification switches. Replayed 0-RTT data could repeat a mutation (a hold, a payment start), and 0-RTT weakens forward secrecy for that data.
- **Only 1-RTT `psk_dhe_ke` resumption is offered.** The PSK is combined with a fresh X25519 exchange, so a leaked ticket key does not expose past traffic. `psk_ke` (PSK without a key exchange) is not offered.
- **Tickets on, stateless.** `SSL_OP_NO_TICKET` is cleared and `SSL_CTX_set_num_tickets(c, 1)` is set, only when `tickets: true` is passed (section 7a.1). The session cache stays off: the server keeps no per-client state.
- **Program-supplied keys, window `current + previous`.** `SSL_CTX_set_tlsext_ticket_key_evp_cb` (OpenSSL 3; `SSL_CTX_set_tlsext_ticket_key_cb` on 1.1.1) looks up a key by its 16-byte name in a ring of exactly 2 keys:
  - new tickets are encrypted with `current`;
  - a ticket under `previous` is accepted and re-issued under `current`;
  - any other name is a full handshake.

  The ring is set by `tls_stek_set(ctx, ring: Classified[Bytes])`. A key is 80 bytes: name 16, AES-256 key 32, HMAC key 32. Keys are drawn with `random_bytes` (std/crypto/crypto.cm:45).
- **Automatic rotation every hour, with secure erase.** On rotation, `previous` is wiped first with `wipe` (crypto.cm:67, which calls `cr_wipe_raw`, crypto.cm:24, i.e. `OPENSSL_cleanse` in the shim). Then `current` becomes `previous`, and the new key becomes `current`. A shim copy of a key is cleansed in the same call. No key is written to disk, to a Kubernetes Secret, to a log or to an error value (`Classified` makes printing it E0406).
- **Distribution.** A single `stek-rotator` actor, holding a `std/lease` lease (section 9), creates the key and pushes the ring to every gateway over the mTLS mesh (B-2420). A gateway that misses a push keeps its ring until the next push. When its `current` is older than 2 h it drops tickets entirely (full handshakes), so a partitioned gateway never extends a key's life. If every gateway restarts at once, each client simply does one full handshake.
- **Ticket lifetime** is 2 h: one rotation period plus the `previous` window. At most 1 ticket is issued per handshake.

**Prediction P-A9** (judgement on aarch64 with the ARMv8 crypto extensions, credence 50%, unverified). Server CPU per full handshake (ECDSA P-256, X25519) is 150 to 300 us. Resumed 1-RTT `psk_dhe_ke` is 50 to 100 us.

The request's figure of about 35 us assumes `psk_ke`, which guard 2 excludes. The honest target is the `psk_dhe_ke` range. The lane measures both full and resumed handshakes on the Mac, and on Linux arm64 for any claim (AGENTS.md "Thresholds and numbers").

**Reversal trigger R-A7.** If resumption saves less than 30% of handshake CPU in the F5 storm scenario, turn tickets off again: the key-management cost is not repaid.

**This changes a decided item.** DECISIONS 117.335 turned tickets off to keep memory bounded. Server-side tickets are stateless, so memory stays bounded. The change still needs the owner (O15) and a DECISIONS record when the lane lands.

### 7a.3 Kernel TLS: rejected (B-2425)

Linux kTLS (`SSL_OP_ENABLE_KTLS`, or installing traffic keys with `setsockopt(SOL_TLS, ...)`) puts the record layer on the file descriptor. That crosses the boundary of DECISIONS 117.335: OpenSSL, or the kernel acting for it, would read and write the socket outside the reactor's memory-BIO pump (std/tls/tls.cm:1-6). It would also add a kernel-dependent mode to std/tls whose observable behaviour (control records, `KeyUpdate`, sequence numbers) differs by host.

The expected gain does not pay for it here. The workload's cost per write is the syscall and the TCP stack, not the copy: an SSE delta is 16 to 31 bytes (actor-mesh specification). The idea is therefore rejected rather than spiked. B-2425 is marked REJECTED in Relay and removed from the stream. The planner or owner sets it to abandoned, because Relay refuses that move to an agent.

**Reopen trigger.** Only a new owner decision that changes 117.335. A measured bulk-TLS workload (for example, broker fetch over TLS above 1 GB/s per pod) would be the evidence to bring to that decision.

## 8. `std/postgres`: libpq through F2, with epoch fencing (B-2413, B-2421)

**Why libpq here, against SQL_CLIENT_DESIGN.md (C1, O2).** The owner asked for libpq. The current design's reversal trigger names two conditions, and this plan meets both:

- "the owner supplies libpq": in the container image, linked dynamically like OpenSSL for std/tls;
- "a Caiman wait on a foreign descriptor exists": B-2406 adds it, as the restricted intrinsic `__fd_wait` (section 1.1).

libpq also brings TLS, SCRAM, client certificates and COPY, which the wire route would have to write.

The wire route's real advantage is bounded memory. libpq allocates result sets on its own heap. Here it is contained by policy: an interactive service uses Postgres only for narrow writes and keyed reads, and `pg_query` refuses a result over `max_rows` (default 1,000) by using single-row mode (`PQsetSingleRowMode`) and stopping. Lane 338 (wire route) stays queued as the second driver behind the same API.

### 8.1 Foreign-descriptor wait (B-2406), a restricted intrinsic

**`__fd_wait(fd: Int, write: Bool, deadline_ms: Int): Result[IoError, Int]`** (Net, Suspend, Clock) and **`__fd_forget(fd: Int): Int`**.

- Both are listed in `RESTRICTED_INTRINSICS` (prototype/src/pkg.rs:725) and allowed only in `std/postgres/postgres.cm`. Any other file, user code included, gets E1501 (section 1.1). Programs never see a descriptor number.
- `__fd_wait` registers the raw descriptor with the reactor for one direction and suspends until it is ready or the deadline passes. It never reads, writes or closes the descriptor: the foreign library owns it.
- A number outside `0..cap` is `Err(Failed)`.
- Before the foreign library closes the descriptor, the shim's closer calls `__fd_forget(fd)`, and `PQfinish` is wrapped. That avoids the B-1788 class of bug.

**Why this does not reopen 117.335.**

- libpq does its own non-blocking `recv`/`send` inside foreign calls that return at once (`PQconsumeInput`, `PQflush`). The only place where time passes is `__fd_wait`, on the reactor. So the single scheduler, `net_deadline` and cancellation hold.
- The memory-BIO rule of 117.335 governs std/tls and is unchanged.
- One exception remains visible, and it is noted in O2: libpq's own TLS (`sslmode=verify-full`) is libpq's internal OpenSSL acting on libpq's socket. If the owner wants the std/tls boundary for the database link too, the path is the wire driver of lane 338 over std/tls.

The same intrinsic removes the 1 ms foreign pause of the train's `uds_wait_step` (A12), if its owners add `std/uds_tls` to the allowed files. That is a follow-up for them, not part of this stream.

### 8.2 Package shape (`std/postgres/`, layer 2, `[foreign.Pq] link = "pq"`)

- `@foreign(lib: Pq, reason: "...", closes: cm_pq_finish) resource type PgConn closes PgError { }`. Rules D1 to D3 of FFI_DESIGN apply: never in a field, not Send, closed exactly once.
- `enum PgError { Connect, Auth, Timeout, Protocol, Constraint(Int), Serialization, Fenced, TooManyRows, Closed, Other(Int) }`. The `Int` is a SQLSTATE class code. **No server message text crosses into a value.** Server messages can quote parameter values, so they may hold PII. The shim keeps the message in the connection's scratch, and `pg_error_text_into` reveals it only under `cls_reveal_str` (std/classified.cm:80) with an audit entry.
- `pg_connect(conninfo: Classified[Str], deadline_ms: Int): Result[PgConn, ...]` uses `PQconnectStartParams`, then `PQconnectPoll` in a loop over `__fd_wait(PQsocket(c), ...)`.
- `pg_exec_params(c: borrow PgConn, sql: borrow Str, params: borrow Bytes, deadline_ms: Int): Result[PgError, Int]` uses `PQsendQueryParams`, then a `PQconsumeInput`/`PQisBusy` loop over `__fd_wait`. It returns the affected-row count. Parameters are a packed text vector built with `pg_params_*`.
  - **No API accepts SQL concatenated from values.** The SQL must be a literal or a `static`. A lint row checks that std/postgres call sites pass a string literal as `sql`. It is a lint, not a new error code.
- `pg_query_params(...): Result[PgError, PgRows]` returns at most `max_rows` rows, read in single-row mode.
- `pg_begin`, `pg_commit` and `pg_rollback` are typed: `with tx = pg_begin(c)? { ... }` commits only on an explicit `pg_commit(tx)?`. The tx's `on_unwind` rolls back (examples/recipes/018-with-linear-resource-and-try.cm:6-9).

### 8.3 Fencing and idempotency helpers (B-2421)

A write by a single-writer actor carries `(fence_key, epoch, idempotency_key)`. `pg_fenced_tx` runs, in one transaction:

1. `UPDATE caiman_fence SET epoch = $2 WHERE fence_key = $1 AND epoch <= $2`. Zero rows means a newer epoch already wrote: `Err(PgError::Fenced)` and rollback.
2. `INSERT INTO caiman_idem(key, result) VALUES ($3, $4) ON CONFLICT (key) DO NOTHING RETURNING 1`. Zero rows means a replay: commit and return the stored result.
3. The caller's statements. Each statement that touches fenced rows also carries `AND fencing_epoch <= $epoch`.

Migrations `caiman_fence` and `caiman_idem` are shipped as SQL text in the package. This is the classic storage-side fencing token: a zombie with epoch `e` cannot commit after epoch `e+1` has written, even with arbitrary clock skew.

**Tests.** A scripted Postgres is not available on the host, so validation needs a real server in a container (Colima, VM gate). Until then the lane says "built, not validated" (SQL_CLIENT_DESIGN.md section 8).

## 9. `std/lease`: a general 3-voter lease (B-2400)

`std/lease` extracts CSPARK section 7 (A18) into a reusable package, so std/cspark (B-2391), the broker S1 and std/actor_mesh share one implementation and one simulator.

- **Keys** are byte strings: `section/17`, `partition/tickets.ev42/3`, `slot/12`.
- **Voters** are a fixed set of 3 addresses. Each voter persists, per key, `promised`, `accepted = (epoch, holder, ttl_ms)` and `committed`, in a CRC-framed log fsynced before it answers, as in CSPARK. Voter state for 10,000 keys is about 1 MiB.
- **Messages** keep CSPARK kinds 16 to 23 and the CSPK frame header `u32 length | u32 crc32c | u16 kind | u16 version` (docs/design/CSPARK_PROTOCOL_AND_ENGINE_SPEC.md:110-113). Version 1 adds a `u64 key_hash` and the key bytes.
- **Timing** is configurable. interactive actor-mesh defaults are TTL 2,000 ms, renew every 500 ms, rho 0.01 and delta 100 ms (O5). CSPARK keeps 10 s.
- **Holder validity** ends at `t_send(Accept) + TTL x (1 - rho) - delta`, measured with `monotonic_ms`. After that the holder **must** stop serving writes, whether or not it has heard from a voter.
- **Up-to-date rule** (an addition, needed by the broker S1). A `Prepare` may carry an opaque `(log_epoch, log_end)` pair. A voter that also holds a replica refuses to promise when its own pair is greater. This is Raft's election restriction expressed in the lease, so a new leader always holds every committed entry. The companion broker document, section 5, explains it.
- **API.**
  - `lease_acquire(cl: var LeaseClient, key: borrow Bytes, hint: borrow Bytes, deadline_ms: Int): Result[LeaseError, LeaseGrant]`, where `struct LeaseGrant { epoch: Int, valid_until_ms: Int }`;
  - `lease_renew`, `lease_release`, and `lease_valid(g: borrow LeaseGrant): Bool` (Clock).
  - `LeaseError` is `{ Contended(Int), NoQuorum, Timeout, Stale }`. `Contended(e)` names the epoch that won, so the caller can redirect.
- **Simulator.** `std/lease/sim.cm` runs 3 voters and N clients in one process with seeded message loss, delay, partition (2-vs-1, 1-1-1) and clock skew of up to rho. The invariants I1 to I4 of CSPARK are checked after every step. This is DATA_INFRA_VISION D-B (:54-57).

## 10. `std/actor_mesh` (B-2408, B-2420, B-2431)

### 10.1 Model

- An **actor** is a riverflow that owns its state and reads a bounded `Channel[Envelope]` (capacity 256), as CONCEPTS.md:58 describes.
- An actor kind is registered in a `Registry[Int, F]` of handler functions (core identity feature 2, AGENTS.md). The compiler turns a compile-time registry into a static table.
- Commands are an `enum` with payloads, matched exhaustively (core identity feature 1). No `dyn` is needed on the hot path.
- **Placement.** An actor key (for example `SectionId`) hashes with `bytes_hash64` (B-2392) into one of 256 **slots**. Each slot is held by one pod under a `std/lease` lease on key `slot/<n>`. A pod that holds the lease for slot `n` at epoch `e` hosts every actor of that slot. Leases are per slot, not per actor, so 256 leases renew every 500 ms (1,536 messages per second spread over 3 voters), whatever the actor count.
- **Directory.** Each pod keeps `slot -> (owner_addr, epoch)`, 256 entries. It learns entries from lease `Contended(e)` answers and from a gossip of owned slots on every mesh connection (one frame per second per peer). A stale entry costs one redirect: the receiving pod answers `NotOwner { owner, epoch }`.
- **No location transparency by default** (DECISIONS 78.3d, D27). A remote send is `mesh_ask(m, key, cmd, deadline_ms)`, and its result type says it can fail with `MeshError::{ NotOwner, Timeout, Unreachable, Fenced, Overloaded }`. A local send to an actor on the same pod skips the network but returns the same `Result`.

### 10.2 Envelope and frame (`CAMF`)

`u32 length | u32 crc32c(kind..end) | u16 kind | u16 version | u64 slot_epoch | u64 corr_id | u8 tp_len | traceparent | key | body`

- The fields are big-endian, like CSPK.
- `kind` is 1 Ask, 2 Reply, 3 NotOwner, 4 Gossip, 5 Ping, 6 Pong, 7 Cancel.
- `slot_epoch` is the sender's view of the owner epoch. A receiver whose own epoch for that slot is newer answers `NotOwner`. A receiver whose epoch is older refuses with `Fenced`: it is the zombie.
- `traceparent` is the 55-byte W3C value from `std/apm` when present (train, A19).
- The body is the command encoding: a protobuf message through `std/protobuf` (B-2339) once it lands, or a hand-written fixed layout before that. The frame stays the same either way.

A gRPC adapter (B-2350) is a later transport. It adds no feature, so the hot path uses `CAMF`, as CSPARK's O5 chose for CSPK.

### 10.3 Transport (B-2420)

- Each pod listens on one mTLS port (B-2410).
- There are at most 4 TCP connections per peer pod, each multiplexing asks by `corr_id`. One writer riverflow per connection batches frames. One reader riverflow per connection routes replies to waiting askers through per-ask reply channels, as broker.cm already does per session (broker/broker_std.cm:872-886).
- **Backpressure.** An actor mailbox that is full answers `Overloaded` immediately. Asks never queue without bound. Gateways turn `Overloaded` into HTTP 503 with `Retry-After`.
- **Reconnect** uses jittered backoff from 50 ms to 2 s. A connection lost with asks in flight answers them `Unreachable`. The caller retries with the same idempotency key (section 10.5).

### 10.4 Failover and the zombie argument (B-2431)

**On pod death:**

1. Slot leases expire after TTL x (1 + rho).
2. Surviving pods race `lease_acquire` for the orphan slots. Placement prefers the pod with the fewest slots: a pod waits `slots_held x 20 ms` before trying, which gives a deterministic, self-balancing spread.
3. The winner gets epoch `e+1` and replays each actor of the slot: it loads the latest `CMSNAP01` snapshot and the tail of the actor's partition from the broker (companion broker document, section 7).
4. It starts serving.

**Graceful drain.** On a SIGTERM drain (B-2412), a pod stops each actor, writes a final snapshot, and sends `lease_release`. Others acquire immediately, with no TTL wait.

**Three independent fences make a zombie harmless in a CAP 2-vs-1 split.** The old owner on the minority side, at epoch `e`:

1. **Self-fencing.** It cannot renew (it needs 2 voters), so it stops serving writes at its validity deadline. This holds while clock drift stays within rho.
2. **Broker fencing.** Each actor writes its events with the Kafka idempotent-producer fields `producerId = slot id` and `producerEpoch = e mod 2^15`. After epoch `e+1` has produced, the broker S1 partition leader refuses epoch `e` with error 47 `INVALID_PRODUCER_EPOCH` (companion broker document, section 4). A minority broker cannot commit anything, because a commit needs 2 of 3 replicas.
3. **Store fencing.** A Postgres write goes through `pg_fenced_tx` (section 8.3).

A sale is acknowledged to a buyer **only after** the event is committed by the broker at quorum. A zombie's write is therefore never acknowledged and never visible. This holds even if fence 1 fails, because fences 2 and 3 do not depend on clocks.

**Availability cost (prediction P-A4).**

- A hard pod death makes its slots unavailable for at most TTL x (1+rho) + delta + replay. With the defaults that is 2,020 + 100 + up to 30 ms, about **2.2 s**.
- A graceful drain costs under 50 ms.
- The "< 30 ms" target in the request is the **replay** part only. It is not the detection time. Detection is bounded by the lease TTL, and a shorter TTL means more renew traffic and more false failovers under GC-free but loaded hosts. O5 sets the trade-off.

```mermaid
sequenceDiagram
    participant G as Gateway pod
    participant A as Pod A (owner, epoch e)
    participant V as 3 lease voters (broker pods)
    participant B as caiman-broker partition leader
    participant C as Pod C
    G->>A: CAMF Ask (slot_epoch e)
    A->>B: Produce (producerEpoch e) acks=all
    B-->>A: committed at 2 of 3
    A-->>G: Reply
    Note over A,V: partition: A isolated (1 vs 2)
    A--xV: Renew fails, A self-fences at validity deadline
    C->>V: Prepare/Accept slot epoch e+1
    V-->>C: granted (2 of 3)
    C->>B: Fetch snapshot + tail, replay under 30 ms
    G->>A: Ask (old directory)
    A-->>G: Fenced or no answer
    G->>C: Ask after NotOwner/redirect (slot_epoch e+1)
    A->>B: zombie Produce (producerEpoch e)
    B-->>A: error 47 INVALID_PRODUCER_EPOCH
```

### 10.5 Idempotency end to end

Every command carries a 16-byte `idem_key` chosen by the caller. For interactive sessions it is derived from `client_session_key` and the command ordinal. Each actor keeps the last 4,096 `(idem_key -> reply)` entries in a SwissTable (`hk_upsert_slice`, B-2392) inside its state. The table is part of the snapshot, so a retried command after a failover returns the original reply instead of acting twice.

## 11. Budgets and predictions

These are registered here as design predictions. A lane copies the ones it measures into `bench/primitives/predictions.json` **before** it measures (DECISIONS 87.2). Instruction predictions there must cite the cost model. Time predictions are labelled judgement.

| Id | What | Budget or prediction | Kind |
|---|---|---|---|
| P-A1 | Descriptor table memory at 300,000 descriptors | at most 4 MiB | arithmetic |
| P-A2 | `rt_poll_fds` instructions per wake, 1,000 against 60,000 waiting riverflows with deadlines | growth under 10% | judgement, credence 70% |
| P-A3 | User-space bytes per idle SSE subscriber | at most 1,536 B | judgement, credence 60% |
| P-A4 | Slot unavailability on hard pod death (defaults of O5) | at most 2.2 s; at most 50 ms on drain | arithmetic plus replay prediction |
| P-A5 | Mesh ask round trip, same zone, idle | p50 at most 250 us, p99 at most 1.5 ms | judgement, credence 50% |
| P-A6 | Lease renew traffic, 256 slots | 1,536 messages per second over 3 voters | arithmetic |
| P-A7 | Gateway CPU per proxied request (HTTP/1.1 keep-alive, one mesh ask) | at most 100 us | budget; the broker's measured 45.6 us per Produce (DECISIONS 75.1) is the nearest evidence |
| P-A8 | Idle OpenSSL bytes per server session, `HighThroughput` against `ManyIdle` profile | 32 to 45 KiB, then 5 to 9 KiB; `HighThroughput` streaming unchanged | judgement, credence 60%; measured with `tls_heap_bytes_live` |
| P-A9 | Server CPU per handshake: full, resumed 1-RTT `psk_dhe_ke` (the only resumption offered) | 150 to 300 us; 50 to 100 us | judgement, credence 50%, unverified |
| P-A11 | io_uring batched sends against `write(2)`, 30,000 sends of 64 B | 15 to 35% less CPU per send | judgement, credence 50% |

## 12. Reversal triggers

- **R-A1.** If the paged table costs more than 3% of instructions per wake at 1,000 descriptors, inline the first page (section 3).
- **R-A2.** If process-per-core leaves more than 20% of pod CPU idle while p99 grows because one process is hot, reopen O1 toward B-2376.
- **R-A3.** If libpq's heap grows past 16 MiB per process under interactive actor-mesh load, or an incident traces to libpq blocking the scheduler, switch to the wire driver of lane 338 behind the same API (O2).
- **R-A4.** If slot failover exceeds 3 s at p99 in the harness, revisit O5 (TTL) or add a voter-side heartbeat detector.
- **R-A5.** If mesh frames cost more than 15% CPU per ask against a gRPC adapter on the same host (instruction counts), reconsider CAMF against gRPC (the DX roadmap's reversal style, docs/plans/DX_WASM_H2_GRPC_ROADMAP.md:76).
- **R-A6, R-A7, R-A8.** See sections 7a.1, 7a.2 and 4.5.

## 13. Items and dependency graph

All new items are **draft**, size S or M, with at most 5 blocking criteria each, written as `Acceptance-blocking[n]` notes for the planner to promote. Ids are assigned by Relay. Specs are mirrored in `relay-protocol/work/<id>/`.

| Item | Title (short) | Size | Depends |
|---|---|---|---|
| B-2398 | Paged descriptor table, no poll cliff | M | T0-06, B-1809 |
| B-2405 | epoll and kqueue default, deadline heap, fallback counter | M | B-2398, T0-04, B-2136, B-1788, B-1403, B-596 |
| B-2406 | invisible listen backlog default; `__fd_wait`/`__fd_forget` restricted intrinsics | M | B-2398 |
| B-2412 | `term_signal()` SIGTERM drain channel | S | B-2406 |
| B-2399 | `std/sse` codec and hub over HTTP/1.1 | M | none |
| B-2418 | `std/sse` over HTTP/2 streams | S | B-2399, B-2348 |
| B-2409 | `std/dns` codec and resolver (A, AAAA, SRV) | M | B-372 |
| B-2419 | `std/httpsclient` pooled keep-alive HTTPS client | S | B-1048, B-2409 |
| B-2410 | `std/tls` mTLS contexts and URI SAN | S | B-1050, B-2342 |
| B-2417 | `std/tls` profiles (`HighThroughput` default, `ManyIdle` with release buffers and BIO shrink), heap byte counter | S | B-2410 |
| B-2424 | `std/tls` 1-RTT PSK tickets (no 0-RTT), STEK ring current+previous, hourly rotation with wipe | M | B-2417, B-2420 |
| B-2426 | `io_tcp_write_parts`/`io_file_write_parts` over restricted `writev` intrinsics | S | B-2412 |
| B-2429 | io_uring batched send fast path (Linux, opt-in) | M | B-2426, T0-04 |
| B-2413 | `std/postgres` libpq F2 core | M | B-2406, B-1027 |
| B-2421 | `std/postgres` fencing and idempotency transaction | S | B-2413 |
| B-2400 | `std/lease` 3-voter lease and simulator | M | none |
| B-2408 | `std/actor_mesh` core: slots, directory, host, CAMF | M | B-2400 |
| B-2420 | `std/actor_mesh` mTLS transport and routing | M | B-2408, B-2410, B-2405 |
| B-2431 | `std/actor_mesh` failover, replay and CAP simulation | M | B-2420, B-2427, B-2415 |

```mermaid
flowchart LR
    T006["T0-06 P3 cutover"] --> DT01["B-2398 fd table"]
    B1809["B-1809"] --> DT01
    DT01 --> DT02["B-2405 default reactor + heap"]
    T004["T0-04 / B-2136 kqueue"] --> DT02
    B1788["B-1788 / B-1403 / B-596"] --> DT02
    DT01 --> DT03["B-2406 backlog + fd wait intrinsic"]
    DT03 --> DT04["B-2412 SIGTERM channel"]
    DT03 --> DT11["B-2413 std/postgres"]
    B1027["B-1027"] --> DT11
    DT11 --> DT12["B-2421 pg fencing"]
    DT06["B-2399 std/sse"] --> DT07["B-2418 sse over h2"]
    B2348["B-2348 h2 driver"] --> DT07
    B372["B-372 IPv6/UDP"] --> DT08["B-2409 std/dns"]
    DT08 --> DT09["B-2419 https client"]
    B1048["B-1048"] --> DT09
    B1050["B-1050 / B-2342"] --> DT10["B-2410 mTLS"]
    DT13["B-2400 std/lease"] --> DT20["B-2408 mesh core"]
    DT20 --> DT21["B-2420 mesh transport"]
    DT10 --> DT21
    DT02 --> DT21
    DT21 --> DT22["B-2431 mesh failover"]
    DT17["B-2427 broker election"] --> DT22
    DT18["B-2415 broker snapshots"] --> DT22
    DT10 --> DT32["B-2417 TLS release buffers"]
    DT32 --> DT33["B-2424 STEK tickets"]
    DT21 --> DT33
    DT04 --> DT35["B-2426 write parts"]
    DT35 --> DT36["B-2429 io_uring sends"]
    T004 --> DT36
```

## 14. Open decisions in this document

The full list with recommendations is in `docs/design/DISTRIBUTED_ACTOR_MESH_AND_REACTOR_SCALE_SPEC.md`, section 12. The decisions that touch this document are:

- O1 (multi-core per pod)
- O2 (libpq against the wire route)
- O4 (where the lease voters run)
- O5 (lease timing)
- O6 (where public TLS ends; now recommended: in the gateways, behind an NLB at layer 4)
- O9 (mesh on today's single-thread runtime, before B-2377)
- O14 (the B-614 label)
- O15 (1-RTT PSK session tickets back on, reversing the "no tickets" of DECISIONS 117.335; 0-RTT stays forbidden)
- O16 (the io_uring opt-in send path)
