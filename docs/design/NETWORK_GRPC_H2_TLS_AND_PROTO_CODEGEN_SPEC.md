# Network HTTP/2 Server, TCP/TLS gRPC, `caiman proto` Codegen, and Elastic Actor Mesh Supervision Specification

Status: draft
Area: stdlib-network
Covers: std/h2/, std/tls/, std/httpsclient/, std/grpc_ipc/, std/uds_tls/, std/actor_mesh/, std/dns/, docs/design/PURE_CAIMAN_H2_GRPC_PROTOBUF_SPEC.md

**Date:** 2026-12-30 (base `31a40ea2a`). **Builds on:** [PURE_CAIMAN_H2_GRPC_PROTOBUF_SPEC.md](PURE_CAIMAN_H2_GRPC_PROTOBUF_SPEC.md), [STD_GRPC_IPC.md](../spec/STD_GRPC_IPC.md), [DISTRIBUTED_ACTOR_MESH_AND_REACTOR_SCALE_SPEC.md](DISTRIBUTED_ACTOR_MESH_AND_REACTOR_SCALE_SPEC.md), [STD_ACTOR_MESH.md](../spec/STD_ACTOR_MESH.md), [STD_TLS.md](../spec/STD_TLS.md), [STD_DNS.md](../spec/STD_DNS.md), [STD_RESILIENCE.md](../spec/STD_RESILIENCE.md), and sibling v1 specifications `D1` (Context, Structured Lifetimes & Graceful Drain), `D2` (`@wire` Compile-Time Dependency Injection), and `D3` (5-Phase Middleware & Safe Wire Responses). **Supersedes:** none ([DECISIONS.md](../../DECISIONS.md) wins any conflict).

---

## 0. Plain-English Glossary

Following [START_HERE.md](../../START_HERE.md) §4, compiler, wire-protocol, and distributed-systems terms are defined here on first appearance:

- **Riverflow:** Caiman's lightweight unit of concurrency (`spawn`). Unlike operating-system threads (`512 KiB+` stack each), a suspended riverflow occupies a small fixed heap frame (`~192 B` plus local variables) and yields cooperatively on channel or socket waits.
- **ALPN (`"h2"`):** Application-Layer Protocol Negotiation inside the TLS 1.3 handshake ([STD_TLS.md](../spec/STD_TLS.md)), where client and server agree to speak binary HTTP/2 (`"h2"`) before sending application data.
- **Memory BIO (`BIO_s_mem`):** OpenSSL's in-memory byte buffer. Under `DECISIONS 117.335` ([TLS_BINDING_DESIGN.md](TLS_BINDING_DESIGN.md)), OpenSSL never touches an operating-system socket descriptor; Caiman's reactor pumps encrypted bytes between TCP sockets and OpenSSL memory BIOs so deadlines (`net_deadline`) and riverflow cancellation always work.
- **STEK (Session Ticket Encryption Key):** An 80-byte secret ring (`current` + `previous`, rotated hourly and wiped with `OPENSSL_cleanse`) shared across gateway pods so returning TLS 1.3 clients resume in one network round trip (`1-RTT psk_dhe_ke`) with `0-RTT` replayable early data permanently disabled.
- **HTTP/2 Flow-Control Window (`WINDOW_UPDATE`):** A byte credit counter per connection and per stream (`65,535 B` initial default). A sender must stop sending `DATA` frames when credit reaches zero until the receiver drains buffered data and sends `WINDOW_UPDATE`.
- **Rapid Reset (`CVE-2023-44487`):** A denial-of-service attack where a client opens thousands of HTTP/2 streams (`HEADERS`) and immediately cancels them (`RST_STREAM`), trying to trick a server into spawning unbounded handler work while staying below `MAX_CONCURRENT_STREAMS`.
- **Two-Phase `PING` + `GOAWAY` Drain:** RFC 9113 §6.8 graceful shutdown sequence. Phase 1 announces an upper-bound stream ID (`2^31 - 1`) plus a `PING` to measure round-trip time; once the `PING` acknowledgement arrives, Phase 2 sends the exact final accepted stream ID so zero in-flight client requests are dropped during pod rolling updates.
- **Lexical Arena DTO:** A generated Data Transfer Object (`struct` / `enum`) decoded inside `arena a budget N { ... }` so sub-slices borrow directly from the wire buffer or allocate from a bump pointer freed in `O(1)` at RPC exit, with zero tracing garbage collector.
- **Supervision Tree (`OneForOne`, `RestForOne`) & Poison-Message DLQ:** A parent riverflow watching child actors. `OneForOne` restarts only the crashed child; `RestForOne` restarts the crashed child plus downstream children started after it. A message that crashes an actor repeatedly (`>= 3` deliveries) is quarantined to a Dead-Letter Queue (`DLQ`) with an audit hash instead of crash-looping the pod.
- **Headless Service `SRV` Watch & Rendezvous (`HRW`) Rebalancing:** Kubernetes DNS (`_port._tcp.<svc>.<ns>.svc.cluster.local`) returns individual pod endpoints (`SRV` + `A`/`AAAA`). Highest Random Weight (`HRW`) hashing assigns each of the 256 actor slots to the peer maximizing `ch64(slot || peer)`, moving only the mathematical minimum `~256 / (N + 1)` slots when Horizontal Pod Autoscaler (HPA) adds or removes pods.

---

## 1. Reconciliation Audit (`tw27..tw37` Baseline vs. `D4` Scope)

Trains `tw27` through `tw37` landed the pure-Caiman codecs, reactor scaling (`B-2398`, `B-2405`), TLS 1.3 memory-BIO extensions (`B-2410`, `B-2417`, `B-2424`), local sidecar gRPC (`B-2387`, `B-2388`), DNS (`B-2409`), resilience (`B-2473..B-2477`), and static 3-pod actor mesh (`B-2408`, `B-2420`, `B-2431`). This specification reconciles those landed packages—without duplicating a single wire parser—with the three remaining v1 production pieces:

| Subsystem | Landed in `tw27..tw37` (Verified Grounding) | Gap Closed by `D4` |
|---|---|---|
| **HTTP/2 Framing, HPACK & SSE** | `std/h2/frame.cm`, `std/h2/hpack.cm`, `std/h2/fsm.cm` (`136 B` header + `32 B/slot` open-addressed FSM), `std/h2/h2_sse.cm` (`H2SseMux`, `B-2418`), `0` `@foreign`. | `std/h2_server/`: TCP + TLS 1.3 / mTLS (`ALPN "h2"`) + opt-in `h2c` server driver over 300k-fd reactor, `io_tcp_write_parts` (`writev`), channel-coupled `WINDOW_UPDATE`, Rapid Reset token bucket, and `D1`-wired `PING`/`GOAWAY` drain. |
| **TLS 1.3, mTLS & Pooled Client** | `std/tls/tls.cm` (`TlsProfile::{HighThroughput, ManyIdle}`, `TlsStekRing` 1-RTT, `tls_ctx_server_mtls*`, `tls_ctx_set_alpn_h2`, `tls_peer_uri_san_into`), `std/httpsclient/` (per-connection riverflow keep-alive pool, single-flight H2). | True N-stream concurrent multiplexing per H2 connection in `GrpcChannelPool` (`@wire` `app`-lifetime resource) with `P2C` routing, `GOAWAY` failover, keepalive `PING`, and [STD_RESILIENCE.md](../spec/STD_RESILIENCE.md) breaker/bulkhead/hedging hooks. |
| **Protobuf & gRPC Transport** | `std/grpc_ipc/` (`protobuf.cm`, `grpc_wire.cm`, `apm_trailer.cm`, `0` `@foreign`, [STD_GRPC_IPC.md](../spec/STD_GRPC_IPC.md)) + `std/uds_tls/` (`AF_UNIX` `0600` sidecar mTLS, [STD_UDS_TLS.md](../spec/STD_UDS_TLS.md)); `std/httpnet.cm` is HTTP/1.1 only ([STD_HTTP.md](../spec/STD_HTTP.md)). | `std/grpc_net/`: Unary, Server-Streaming, Client-Streaming, and Bidirectional-Streaming over TCP+TLS/mTLS, automatic `D1` `Context` (`grpc-timeout`, `traceparent`, `x-caiman-apm`) & `RST_STREAM` cancel, `D3` 5-phase middleware + `GrpcSafeStatus`, `grpc.health.v1.Health`, and optional static reflection. |
| **`.proto` Schema Tooling** | Hand-written `protobuf.cm` calls; `caiman proto` sketched in [PURE_CAIMAN_H2_GRPC_PROTOBUF_SPEC.md](PURE_CAIMAN_H2_GRPC_PROTOBUF_SPEC.md) §2 (`B-2340`, `B-2343`). | `caiman proto generate` in `prototype/src/proto_gen.rs` (`0` external `protoc`), `[(caiman.classified) = true]` -> `Classified[Str\|Bytes\|Int]`, `PV-1` window guards, `@wire` server `trait` ports, typed clients, and `--seed` zero-socket loopback transport. |
| **Actor Mesh & Discovery** | `std/actor_mesh/` (`camf.cm`, `lease_port.cm`, `directory.cm`, `host.cm`, `failover.cm`, `transport/`, [STD_ACTOR_MESH.md](../spec/STD_ACTOR_MESH.md), `docs/spec/STD_ACTOR_MESH.md`) + `std/dns/` (`SRV`/`A`/`AAAA` + `DnsCache`, [STD_DNS.md](../spec/STD_DNS.md)). | `std/actor_mesh/supervisor.cm` (`OneForOne`, `RestForOne`, intensity window, jittered backoff, poison-message DLQ + `CAIMAUD1`) and `discovery.cm` + `rebalance.cm` (K8s Headless Service DNS `Watch[MeshTopology]` + HRW `1 -> 3 -> 10 -> 3` rebalancing `<= 2.5 s`, `0` split-brain). |

### 1.1 Simplicity Doctrine & Complexity Ratchet Admission Table

All four capabilities ship strictly as **Layer 4** standard-library packages and one Rust CLI subcommand (`caiman proto generate`), spending **zero** language surface budget under [SIMPLICITY_DOCTRINE.md](SIMPLICITY_DOCTRINE.md) §§6–7 (`tools/complexity_ratchet.py` committed counts: `reserved_keywords = 30/35`, `contextual_words = 13/10`, `directive_words = 1`, `grammar_productions = 127`, `error_codes = 99/120`, `warning_codes = 15/40`):

| Pillar | One-Line Child Sentence | 3-Line `.cm` Example | Boilerplate Replaced | Explicit Non-Goals | `complexity_ratchet.py` Delta | Removal Plan | Layer |
|---|---|---|---|---|---|---|---|
| **`std/h2_server`** | `std/h2_server` accepts many HTTP/2 streams on one TLS connection, slows fast senders down when handlers are busy, and finishes open requests cleanly on shutdown. | `let srv = h2_server_listen(cfg, drain_watch)?;`<br>`h2_server_serve(srv, app_router)?;`<br>`h2_server_join_drain(srv)?;` | ~450 lines per service of manual `tls_accept`, 9-byte H2 frame loops, HPACK rings, `WINDOW_UPDATE` math, and `GOAWAY` timers. | No HTTP/3 / QUIC over UDP (`v1.2+`); no server push (`SETTINGS_ENABLE_PUSH = 0`); no kernel TLS (`kTLS` rejected by `DECISIONS 117.335`). | `+0` keywords, `+0` contextual words, `+0` directives, `+0` productions, `+0` `E####`, `+0` `W####`. | Delete `std/h2_server/`; services fall back to `std/httpnet.cm` (HTTP/1.1) or `std/uds_tls/` sidecar IPC. | `L4` (library `layer = 3`) |
| **`std/grpc_net`** | `std/grpc_net` runs typed unary and streaming gRPC calls over pooled TLS connections while carrying deadlines, traces, and safe error statuses automatically. | `let pool = grpc_pool_connect(pool_cfg)?;`<br>`let cli = ticket_client_new(pool);`<br>`let resp = cli.hold_seats(ctx, req)?;` | ~300 lines per RPC service of 5-byte frame slicing, `grpc-timeout` math, `traceparent` headers, channel pools, and error scrubbing. | No dynamic runtime reflection (`FileDescriptorProto` tables are build-time static `Bytes`); no `deflate`/`snappy` compression in v1 (`identity` only). | `+0` across all 6 ratchet counters (`GrpcSafeStatus` uses existing `opaque` `E0706`; hedging uses `E0408`). | Delete `std/grpc_net/`; keep `std/grpc_ipc/` pure codecs for `AF_UNIX` IPC. | `L4` (library `layer = 4`) |
| **`caiman proto generate`** | `caiman proto` turns a `.proto` schema file into plain Caiman structs, traits, and wire codecs with classified fields already wrapped for safety. | `// generated from ticket.proto`<br>`let req = HoldReq { section: 12, buyer_email: classify(raw)? };`<br>`let wire = hold_req_encode_audited(req, audit_ch)?;` | ~80–250 lines per `.proto` message of error-prone varint/tag offsets, `oneof` dispatch, `Classified[T]` wrapping, and size-lint splits. | No `proto2` (`required`, `group`, `extensions`); no runtime code generation or macros; no external `protoc` binary. | `+0` across all 6 `.cm` ratchet counters (`.proto` diagnostics `P0001..P0012` live exclusively in the CLI subcommand). | Generated `.cm` files are plain self-contained Caiman code (`0` compiler hooks); deleting `proto_gen.rs` leaves checked-in `.cm` compiling unchanged. | `L4` (CLI tool -> `layer = 3/4` `.cm`) |
| **`std/actor_mesh` Supervision & DNS** | Supervision restarts crashed actors with a cooldown and quarantines broken messages, while DNS watch rebalances the 256 actor slots smoothly as pods scale. | `let topo = mesh_dns_watch_spawn(dns_cfg, drain)?;`<br>`let sup = actor_sup_spawn(sup_cfg, dlq_ch)?;`<br>`mesh_rebalancer_run(sup, lease_cl, topo)?;` | Ad-hoc `while` restart loops without backoff/DLQ and static 3-IP env strings requiring pod restarts on HPA scale events. | No dynamic Paxos voter membership (the 3 `std/lease` voters remain fixed); no implicit location transparency (`DECISIONS 78.3d`). | `+0` across all 6 ratchet counters (`0` `@foreign` inside `supervisor.cm` and `rebalance.cm`). | Remove `supervisor.cm`, `discovery.cm`, `rebalance.cm`; revert to static peer list in `std/actor_mesh/failover.cm`. | `L4` (library `layer = 2/3`) |

Lower-layer isolation proof ([SIMPLICITY_DOCTRINE.md](SIMPLICITY_DOCTRINE.md) §7): `tools/layer_check.sh` vocabulary allowlists `tools/layers/L0.words` through `L3.words` remain untouched (`0` words added).

---

## 2. Ergonomic HTTP/2 & gRPC Over TCP + TLS 1.3 / mTLS (`std/h2_server`, `std/grpc_net`)

### 2.1 Package Topology & `DECISIONS 117.335` F2 Handle Discipline

To satisfy [PACKAGES.md](../spec/PACKAGES.md) (`max_exposed <= 200`) and [SIZE_LINTS.md](../spec/SIZE_LINTS.md) (`max_fn_lines <= 60`, `max_nesting <= 4`, `max_params <= 6`, `max_file_lines <= 500`, `0` `allow:` overrides), the network stack is factored into two `0`-`@foreign` packages above `std/h2`, `std/tls`, and `std/grpc_ipc`:

1. **`std/h2_server/` (`layer = 3`, `depends = ["std", "h2", "tls"]`, `opaque = ["H2Server", "H2ResetBucket", "H2StreamTx", "H2StreamRx"]`):**
   - `config.cm`: `H2TransportMode`, `H2ServerConfig`, `H2ServerError`, `H2ResetBucket` token-bucket arithmetic.
   - `conn_driver.cm`: per-connection riverflow owning `Conn` + `Option[TlsSession]`, coalesced frame writer (`io_tcp_write_parts` for `h2c`, 16 KiB record coalescing for `TlsSession`), Rapid Reset pre-dispatch coalescer, and two-phase `PING`/`GOAWAY` FSM.
   - `stream_io.cm`: channel-coupled `WINDOW_UPDATE` credit recycling, `H2StreamRx` / `H2StreamTx`, and `H2SseMux` delegation (`std/h2/h2_sse.cm`) when `accept: text/event-stream` is routed.
   - `server.cm`: `tcp_listen_at` accept loop (`RT_LISTEN_BACKLOG = 4096` on the paged 300k-fd `epoll`/`kqueue`/`io_uring` reactor), connection/stream permit semaphores, and `D1` `DrainWatch` integration.
2. **`std/grpc_net/` (`layer = 4`, `depends = ["std", "h2", "tls", "dns", "apm", "obs", "auth", "authz", "resilience", "grpc_ipc", "h2_server"]`, `opaque = ["GrpcServer", "GrpcChannelPool", "GrpcSafeStatus", "GrpcServerSendStream", "GrpcServerRecvStream", "GrpcClientRecvStream", "GrpcBidiStream"]`):**
   - `status.cm`: `GrpcNetError`, opaque `GrpcSafeStatus`, PII-scrubbed status catalog mapping, and `D3` `SafeWireResponse` bridge.
   - `context_wire.cm`: `D1` `Context` <-> `grpc-timeout`, W3C `traceparent`, `x-caiman-tenant`, and internal-mTLS `"CAPM"` v1 binary span trailers (`std/grpc_ipc/apm_trailer.cm`).
   - `middleware.cm`: `D3` 5-phase pipeline (`Observe -> Protect -> Authn/Authz -> Validate -> Sanitize`).
   - `streaming.cm`: Unary, Server-Streaming, Client-Streaming, and Bidirectional-Streaming drivers with per-message lexical `arena`.
   - `health_reflect.cm`: `grpc.health.v1.Health` (`Check` & `Watch`) and opt-in static `grpc.reflection.v1.ServerReflection`.
   - `client_pool.cm`: `@wire` `app`-lifetime `GrpcChannelPool` with `N` multiplexed TLS 1.3 connections, `P2C` stream placement, keepalive `PING`, reconnect, and `std/resilience` circuit-breaker/bulkhead/hedged-read hooks.

**Preserving Stage-F2 `TlsSession` Linearity ([FFI_DESIGN.md](FFI_DESIGN.md) §18, `DECISIONS 117.335`):**
Because `TlsSession` (`std/tls/tls.cm:30`) and `Conn` are non-`Send` linear handles that cannot be placed inside a `struct` (`E1505`) or shared across riverflows, **exactly one connection driver riverflow** (`_h2_conn_driver`) owns `(conn: Conn, tls: Option[TlsSession])` as stack locals for the lifetime of the TCP connection. Stream handler riverflows communicate with `_h2_conn_driver` strictly over typed bounded channels (`Channel[H2InChunk]` and `Channel[H2OutCmd]`). OpenSSL never sees a file descriptor.

### 2.2 Per-Connection Riverflow, Flow Control, Rapid Reset, and Two-Phase `PING`/`GOAWAY` Drain

```mermaid
flowchart LR
    Sock["Conn + Option[TlsSession]<br/>(Memory BIOs / writev)"] <--> Drv["_h2_conn_driver Riverflow<br/>(std/h2/fsm + HPACK + ResetBucket)"]
    Drain["D1 DrainWatch<br/>(term_signal SIGTERM)"] -->|"Phase 1: GOAWAY(2^31-1) + PING<br/>Phase 2: GOAWAY(last_sid)"| Drv
    Drv -->|"H2InChunk (DATA/END/RST)"| RxCh["Bounded Channel[H2InChunk]<br/>(cap = 16)"]
    RxCh --> Worker["Stream Riverflow (1 per RPC)<br/>(Child D1 Context + Lexical Arena)"]
    Worker -->|"H2OutCmd (HEADERS/DATA/RecycleWindow)"| TxCh["Bounded Channel[H2OutCmd]<br/>(cap = 64)"]
    TxCh --> Drv
```

#### Exact `std/h2_server` Surface Types and Signatures (`Result[E, T]` Error-First)

```caiman
enum H2TransportMode {
    Tls13AlpnH2 { tls_ctx: Int },
    Mtls13AlpnH2 { tls_ctx: Int, required_spiffe_prefix: Str },
    CleartextTrustedMesh,
}

struct H2ServerConfig {
    bind_host: Str,                 // e.g. "0.0.0.0" or "127.0.0.1"
    bind_port: Int,                 // 0..65535
    transport: H2TransportMode,
    max_conns: Int,                 // default: 4_096 (1..65_536)
    max_global_streams: Int,        // default: 16_384 (1..262_144)
    max_streams_per_conn: Int,      // SETTINGS_MAX_CONCURRENT_STREAMS, default: 128
    initial_stream_window: Int,     // SETTINGS_INITIAL_WINDOW_SIZE, default: 65_535
    initial_conn_window: Int,       // connection window, default: 1_048_576 (1 MiB)
    max_frame_size: Int,            // SETTINGS_MAX_FRAME_SIZE, default: 16_384
    max_header_list_bytes: Int,     // SETTINGS_MAX_HEADER_LIST_SIZE, default: 16_384
    handshake_timeout_ms: Int,      // default: 5_000
    idle_conn_timeout_ms: Int,      // default: 60_000
    stream_write_stall_ms: Int,     // send_win == 0 eviction, default: 15_000
    rst_burst_capacity: Int,        // Rapid Reset burst tokens, default: 100
    rst_refill_per_sec: Int,        // Rapid Reset refill rate, default: 50
    drain_budget_ms: Int,           // SIGTERM drain ceiling, default: 25_000
}

enum H2ServerError {
    BindFailed,
    TlsHandshakeFailed,
    AlpnMismatch,
    PeerCertUnauthorized,
    ProtocolError(Int),
    RapidResetDetected,
    Draining,
    Overloaded,
    Timeout,
    Closed,
}
impl Error for H2ServerError { code: "E_H2_SERVER", retryable: false, personal: false }

pub fn h2_server_config_default(host: Str, port: Int, tls_ctx: Int): H2ServerConfig;

pub fn h2_server_listen(
    cfg: H2ServerConfig,
    drain: borrow DrainWatch
): Result[H2ServerError, H2Server] with Net, Suspend, Spawn, Clock;

pub fn h2_server_local_port(srv: borrow H2Server): Int;

pub fn h2_server_serve[R: H2StreamHandler](
    srv: var H2Server,
    handler: borrow R
): Result[H2ServerError, Unit] with Net, Suspend, Spawn, Clock, Foreign[Tls];
```

#### Core Operational Mechanics

1. **TLS 1.3 ALPN `"h2"`, mTLS SPIFFE Verification, & STEK 1-RTT:**
   - Server contexts created with `tls_ctx_server_opts(cert, key, profile, tickets)` or `tls_ctx_server_mtls_opts(cert, key, ca, profile, tickets)` call `tls_ctx_set_alpn_h2(ctx, true)` at startup (`std/tls/tls.cm:207`). `TlsProfile::HighThroughput` is the default for internal gRPC services; `TlsProfile::ManyIdle` (with `SSL_MODE_RELEASE_BUFFERS` + `> 4 KiB` drained BIO shrink) + `tls_stek_attach(ctx, stek_ring)` is selectable for public NLB gateways.
   - Immediately after `tls_accept(conn, sess, cfg.handshake_timeout_ms)` succeeds, `_h2_conn_driver` verifies `tls_version(sess) == 772` (`TLS 1.3`) and `tls_alpn_into(sess, alpn_buf) == 2` (`"h2"`). In `Mtls13AlpnH2` mode, it reads `tls_peer_uri_san_into(sess, san_buf)` and enforces prefix match against `required_spiffe_prefix` before reading the 24-byte HTTP/2 preface (`Err(H2ServerError::PeerCertUnauthorized)` closes the socket immediately).
2. **Coalesced Vectored Writes (`writev` / Single-Record TLS Pump):**
   - Each reactor wake of `_h2_conn_driver` drains up to `64` queued `H2OutCmd` items from active streams plus pending control frames (`SETTINGS` ACK, `PING` ACK, `WINDOW_UPDATE`).
   - On `CleartextTrustedMesh` (`h2c`), frame headers (`9 B`) and borrowed `Bytes` payloads pack into a `vb_` buffer flushed in one `io_tcp_write_parts(conn, parts, write_ms)` syscall (`std/io.cm:780`, backed by `writev(2)`).
   - On TLS connections, pending frames are serialized into a single `16,384 B` plaintext staging slice and encrypted in one `tls_mem_send` + `tls_flush` pass (`1` TLS 1.3 AEAD record + `1` `tcp_write` per batch).
3. **Channel-Coupled Flow Control (`WINDOW_UPDATE` Backpressure):**
   - Initial connection `SETTINGS` upgrades connection receive window from `65,535 B` to `cfg.initial_conn_window` (`1 MiB`) via an immediate stream-`0` `WINDOW_UPDATE`, while keeping per-stream `SETTINGS_INITIAL_WINDOW_SIZE = 65,535 B`.
   - Inbound `DATA(len = k)` decrements connection and stream receive windows via `h2_window_recv_consume(fsm, sid, k)`. **Zero `WINDOW_UPDATE` is emitted on socket read.**
   - Only when the stream handler riverflow pulls `H2InChunk` from `rx_ch` (`recv`) does `H2StreamRx` enqueue `H2OutCmd::RecycleWindow { sid, bytes: k }`. `_h2_conn_driver` batches recycled credit per stream and emits `WINDOW_UPDATE` when `unacked_credit >= initial_stream_window / 2` (or connection `unacked_conn_credit >= initial_conn_window / 2`), guaranteeing unread buffered bytes per stream never exceed `65,535 B`.
4. **Rapid Reset (`CVE-2023-44487`) Token-Bucket Containment:**
   - Each connection holds a 32-byte `H2ResetBucket` (`tokens_milli`, `last_refill_ms`, `burst_milli = cfg.rst_burst_capacity * 1000`, `rate_per_ms = cfg.rst_refill_per_sec`).
   - **Same-Read Coalescing:** `_h2_conn_driver` parses all complete 9-byte frames present in the decrypted read buffer before spawning new stream riverflows. If `HEADERS(sid)` and `RST_STREAM(sid)` arrive in the same read batch, **zero stream riverflow is spawned** and `tokens_milli` is charged `1,000` (`1` full reset token).
   - Client `RST_STREAM` within `50 ms` of stream creation charges `1,000`; later client `RST_STREAM` charges `250`. Server-initiated `RST_STREAM` (e.g., deadline expiry) charges `0`.
   - When `tokens_milli < 0`, `_h2_conn_driver` emits `GOAWAY(last_peer_sid, H2_ERR_ENHANCE_YOUR_CALM = 11, "rapid_reset_limit")`, increments `caiman_h2_rapid_reset_goaway_total`, refuses all new streams, and closes the connection after active legitimate streams drain (bounded by `1,000 ms`).
5. **Two-Phase `PING` + `GOAWAY` Graceful Drain Wired to `D1` `DrainState`:**
   - When `D1`'s `DrainWatch` transitions to `DrainPhase::Draining` (triggered by `term_signal()` receiving `15` / `SIGTERM`, `B-2412`):
     * **Step 1 (`t = 0 ms`):** Acceptor closes the listening socket; `grpc.health.v1.Health` flips all services to `NOT_SERVING`; every `_h2_conn_driver` sends `GOAWAY(last_stream_id = 2147483647, H2_ERR_NO_ERROR = 0)` + `PING(opaque = 0x434D445241494E31)`.
     * **Step 2 (`t = min(ping_ack_ms, 1_000 ms)`):** Upon receiving matching `PING(ACK)` (or `1,000 ms` ceiling), `_h2_conn_driver` sends `GOAWAY(last_stream_id = fsm.last_peer_sid, H2_ERR_NO_ERROR = 0)` and rejects any higher stream ID with `RST_STREAM(REFUSED_STREAM)`.
     * **Step 3 (`t <= cfg.drain_budget_ms`, default `25,000 ms` under K8s `30 s` grace):** Connections exit cleanly as `active_streams` reaches `0`. Any stream still running at `drain_budget_ms` has its `D1` `Context` cancelled (`CancelReason::ServerDrain`), emits trailers-only `GrpcStatus::Unavailable` (`14`) or `RST_STREAM(CANCEL)`, and flushes `tls_shutdown_send` before `exit(0)`.

### 2.3 `std/grpc_net`: All 4 RPC Shapes, `D1` `Context` Wire Propagation, `D3` Middleware, Health, and `GrpcChannelPool`

#### Exact `std/grpc_net` Types and Function Signatures (`Result[E, T]` Error-First)

```caiman
/// Opaque wire-safe gRPC status (`E0706` outside `std/grpc_net`). Raw internal errors or `Classified[T]`
/// strings can never be placed into `grpc-message` directly (`D3` SafeWireResponse invariant).
struct GrpcSafeStatus {
    code: GrpcStatus,
    public_msg: Str,
    retry_pushback_ms: Int,
}

pub fn grpc_safe_ok(): GrpcSafeStatus;
pub fn grpc_safe_status(code: GrpcStatus, catalog_static_msg: Str): GrpcSafeStatus;
pub fn grpc_safe_from_error[E: Error](err: borrow E, obs_log: var Bytes): GrpcSafeStatus;

enum GrpcNetError {
    Status(GrpcStatus, Str),
    DeadlineExceeded,
    Canceled,
    PoolClosed,
    BreakerOpen(Int),
    BulkheadFull,
    ConnectFailed,
    TlsVerifyFailed,
    WireError(GrpcError),
    ProtoDecode(ProtoError),
}
impl Error for GrpcNetError { code: "E_GRPC_NET", retryable: true, personal: false }

struct GrpcStreamSummary { frames_sent: Int, bytes_sent: Int }

/// Typed server & client streaming endpoints over bounded HTTP/2 channels (`cap = 16`).
struct GrpcServerSendStream[T] { tx_ch: Channel[Bytes], max_msg_bytes: Int, sent_n: Int, sent_b: Int }
struct GrpcServerRecvStream[T] { rx_ch: Channel[Bytes], max_msg_bytes: Int }
struct GrpcClientRecvStream[T] { rx_ch: Channel[Result[GrpcNetError, Bytes]], cancel_ch: Channel[Int], max_msg_bytes: Int }
struct GrpcBidiStream[Req, Resp] {
    tx_ch: Channel[Bytes],
    rx_ch: Channel[Result[GrpcNetError, Bytes]],
    cancel_ch: Channel[Int],
    max_send_bytes: Int,
    max_recv_bytes: Int,
}

pub fn grpc_server_send[T](
    s: var GrpcServerSendStream[T],
    ctx: borrow Context,
    msg: borrow T,
    enc: fn(borrow T, var Bytes): Result[ProtoError, Unit]
): Result[GrpcNetError, Unit] with Suspend, Clock;

pub fn grpc_server_recv[T](
    s: var GrpcServerRecvStream[T],
    ctx: borrow Context,
    dec: fn(borrow Bytes, Int, Int): Result[ProtoError, T]
): Result[GrpcNetError, Option[T]] with Suspend, Clock;

pub fn grpc_client_recv[T](
    s: var GrpcClientRecvStream[T],
    ctx: borrow Context,
    dec: fn(borrow Bytes, Int, Int): Result[ProtoError, T]
): Result[GrpcNetError, Option[T]] with Suspend, Clock;

pub fn grpc_bidi_send[Req, Resp](
    s: var GrpcBidiStream[Req, Resp],
    ctx: borrow Context,
    msg: borrow Req,
    enc: fn(borrow Req, var Bytes): Result[ProtoError, Unit]
): Result[GrpcNetError, Unit] with Suspend, Clock;

pub fn grpc_bidi_close_send[Req, Resp](s: var GrpcBidiStream[Req, Resp]): Result[GrpcNetError, Unit] with Suspend;
```

#### Wire Semantics Across All 4 RPC Shapes

| RPC Shape | Client -> Server Wire Flow | Server -> Client Wire Flow | Memory & Backpressure Invariant |
|---|---|---|---|
| **1. Unary (`1 -> 1`)** | `HEADERS(POST)` + `DATA(END_STREAM, 5B + proto)` | `HEADERS(:status 200)` + `DATA(5B + proto)` + `HEADERS(END_STREAM, grpc-status)` (or trailers-only on error) | Single lexical `arena rpc_arena budget max_msg_bytes` freed in `O(1)` when handler returns. |
| **2. Server-Streaming (`1 -> N`)** | `HEADERS(POST)` + `DATA(END_STREAM, 5B + proto)` | `HEADERS(:status 200)` -> `N x DATA(5B + proto)` -> `HEADERS(END_STREAM, grpc-status)` | `grpc_server_send` blocks when `tx_ch` (`cap = 16`) is full because peer H2 send window is `0`; zero unbounded queue growth. |
| **3. Client-Streaming (`N -> 1`)** | `HEADERS(POST)` -> `N x DATA(5B + proto)` -> `DATA(END_STREAM, 0B)` | `HEADERS(:status 200)` + `DATA(5B + proto)` + `HEADERS(END_STREAM, grpc-status)` | Reassembler splits 5-byte gRPC frames across arbitrary H2 `DATA` boundaries; each `grpc_server_recv` runs in its own per-message lexical `arena` (`O(1)` steady-state RSS over `10^6` messages). |
| **4. Bidirectional (`N -> M`)** | `HEADERS(POST)` -> `N x DATA` -> `grpc_bidi_close_send` (`END_STREAM` half-close) | `HEADERS(:status 200)` -> `M x DATA` (independent concurrent riverflow) -> `HEADERS(END_STREAM, grpc-status)` | Independent inbound `rx_ch` (`WINDOW_UPDATE`-coupled) and outbound `tx_ch`; client half-close transitions stream to `HalfClosedRemote` while server finishes streaming. |

#### Automatic `D1` `Context` Propagation & Immediate `RST_STREAM` Cancellation

1. **Client Egress Encoding (`context_wire.cm`):**
   - Computes `rem_ns = ctx_remaining_ns(ctx)`. If `rem_ns <= 0`, returns `Err(GrpcNetError::DeadlineExceeded)` without touching the pool. Otherwise emits `grpc-timeout: <grpc_format_timeout(rem_ns)>` (`std/grpc_ipc/grpc_wire.cm:147`).
   - Formats `ctx_trace(ctx)` as 55-byte W3C `traceparent` (`00-<trace_id_32hex>-<span_id_16hex>-<flags_2hex>`, [STD_APM.md](../spec/STD_APM.md)).
   - Appends `x-caiman-apm-req: bin` **only** when the pool target is configured as `Mtls13AlpnH2` internal mesh.
   - If the caller's parent `D1` `Context` cancels mid-RPC, the client immediately sends `RST_STREAM(sid, H2_ERR_CANCEL = 8)` to `_grpc_conn_driver` and releases its local wait.
2. **Server Ingress Reconstruction & Unwind (`G7`):**
   - Parses `grpc-timeout` (`grpc_parse_timeout_ns`, clamped to `server_cfg.max_rpc_timeout_ns`, default `30 s`) and `traceparent` (`apm_parse_traceparent`, minting a fresh trace if absent or untrusted).
   - Creates a child `Context` registered in the runtime O(log n) deadline min-heap (`B-2405`).
   - On `RST_STREAM` arrival, socket EOF, or deadline expiry, `_h2_conn_driver` cancels the stream's `Context` and invokes `cancel(stream_riverflow_handle)`. At the next `Suspend` point (`recv`, `send`, `__fd_wait`, `pg_exec_params`), the stream riverflow unwinds all linear resources (`PgTx` rolls back, `BulkheadPermit` and `ProbePermit` return tokens via `on_unwind`, lexical `arena` pops in `O(1)`).

#### Native Integration with `D3` 5-Phase Middleware, Health (`Check` & `Watch`), and Optional Reflection

1. **Fixed 5-Phase `D3` Pipeline (`middleware.cm`):**
   - **Phase 1 (`Observe`):** Starts `std/apm` span (`apm_span_start`), increments `std/obs` `grpc_server_in_flight`, and on completion records latency histogram + `"CAPM"` v1 binary/hex `x-caiman-apm` trailer (`grpc_apm_pack_hex`, `std/grpc_ipc/apm_trailer.cm:34`) strictly for authenticated internal mTLS peers (omitted on external ingress).
   - **Phase 2 (`Protect`):** Evaluates `std/resilience` `gcra_check_slice` (per tenant/IP), `adaptive_try_acquire`, and per-method `bulkhead_try_acquire`. Rejection emits trailers-only `GrpcStatus::ResourceExhausted` (`8`) with `x-retry-after-ms` metadata (`0` heap allocations).
   - **Phase 3 (`Authn/Authz`):** Validates mTLS peer `GEN_URI` SPIFFE ID and/or `authorization` PASETO v4 / JWT bearer credential ([STD_AUTH.md](../spec/STD_AUTH.md)) against [STD_AUTHZ.md](../spec/STD_AUTHZ.md) (`Capability` / `AuthProof` witness attached to request context; failure emits `Unauthenticated` `16` or `PermissionDenied` `7`).
   - **Phase 4 (`Validate`):** Enforces `:method == "POST"`, `content-type` starting with `"application/grpc"`, `te == "trailers"`, 5-byte compression flag (`0`; `1` -> `Unimplemented` `12`), `msg_len <= max_recv_msg_bytes` (`ResourceExhausted` `8`), and total `proto3` decode (`InvalidArgument` `3` on malformed wire bytes).
   - **Phase 5 (`Sanitize`):** Converts handler `Result[AppError, Resp]` into wire trailers strictly via opaque `GrpcSafeStatus`, guaranteeing zero raw internal exception text or `Classified[T]` leakage (`G5`).
2. **Built-in Health & Static Reflection (`health_reflect.cm`):**
   - `grpc.health.v1.Health/Check` (unary) and `grpc.health.v1.Health/Watch` (server-streaming backed by `Watch[HealthServingStatus]`) ship enabled by default. Entering `D1` `DrainState` atomically publishes `NOT_SERVING` to all active `Watch` streams before Phase-1 `GOAWAY`.
   - `grpc.reflection.v1.ServerReflection/ServerReflectionInfo` (bidi-streaming) is **off by default** (`enable_reflection: false`) and serves compile-time constant `Bytes` slices generated by `caiman proto generate --emit-descriptors` (`0` runtime type reflection).

#### Pooled Multiplexed Client (`GrpcChannelPool` as `app`-Lifetime `@wire` Resource)

```caiman
struct GrpcPoolConfig {
    target_host: Str,               // DNS name or IP literal
    target_port: Int,
    authority_override: Str,        // SNI / :authority when dialing via K8s headless IP
    transport: H2TransportMode,
    conns_per_endpoint: Int,        // default: 4 (matches ephemeral-port & reactor budget)
    max_streams_per_conn: Int,      // default: 100
    keepalive_ping_ms: Int,         // default: 30_000
    keepalive_timeout_ms: Int,      // default: 5_000
    connect_timeout_ms: Int,        // default: 2_000
    max_send_msg_bytes: Int,        // default: 4_194_304 (4 MiB)
    max_recv_msg_bytes: Int,        // default: 4_194_304 (4 MiB)
}

pub fn grpc_pool_connect(
    cfg: GrpcPoolConfig,
    dns_cache: var DnsCache,
    breaker: var CircuitBreaker,
    bulkhead: var Bulkhead
): Result[GrpcNetError, GrpcChannelPool] with Net, Suspend, Spawn, Clock, Foreign[Dns], Foreign[Tls];

pub fn grpc_pool_call_unary[Req, Resp](
    pool: borrow GrpcChannelPool,
    ctx: borrow Context,
    method_path: Str,
    req: borrow Req,
    enc: fn(borrow Req, var Bytes): Result[ProtoError, Unit],
    dec: fn(borrow Bytes, Int, Int): Result[ProtoError, Resp]
): Result[GrpcNetError, Resp] with Net, Suspend, Clock, Foreign[Tls];

pub fn grpc_pool_call_unary_hedged[Req, Resp](
    pool: borrow GrpcChannelPool,
    ctx: borrow Context,
    witness: borrow IdempotentReadWitness,
    stagger_ms: Int,
    method_path: Str,
    req: borrow Req,
    enc: fn(borrow Req, var Bytes): Result[ProtoError, Unit],
    dec: fn(borrow Bytes, Int, Int): Result[ProtoError, Resp]
): Result[GrpcNetError, Resp] with Net, Suspend, Spawn, Clock, Foreign[Tls];

pub fn grpc_pool_close(pool: own GrpcChannelPool): Result[GrpcNetError, Unit] with Suspend, Clock;
```

- **Multiplexing & `P2C` Selection:** `GrpcChannelPool` maintains `N` (default `4`) warm TLS 1.3 + ALPN `"h2"` connection riverflows per resolved endpoint. Each connection riverflow multiplexes up to `100` concurrent odd stream IDs (`1, 3, ..., 199_999`), routing replies by `stream_id` to per-RPC reply channels. Outbound RPCs sample two healthy connections and pick the one with fewer active streams (`Power-of-Two-Choices`), opening a replacement connection with jittered backoff (`50..2,000 ms`) whenever a connection receives `GOAWAY`, fails a `30 s` keepalive `PING`, or reaches stream-ID exhaustion (`> 2^30`).
- **Compile-Time Safe Resilience Hooks:** Every call checks `breaker_allow` (`960 B` sliding-ring `CircuitBreaker`) and `bulkhead_try_acquire` ([STD_RESILIENCE.md](../spec/STD_RESILIENCE.md)). `grpc_pool_call_unary_hedged` requires an unforgeable `IdempotentReadWitness` (`E0706` / `E0408`), making it a **compile-time error** to hedge or blind-retry a non-idempotent mutating RPC (`G5`).

---

## 3. `caiman proto` Schema Compiler (`prototype/src/proto_gen.rs`)

### 3.1 CLI Interface & Reconciled Codec Foundation

`caiman proto` is built directly into the Rust compiler binary (`prototype/src/proto_gen.rs`), requiring **zero** external `protoc`, C++, or Python installation:

```text
caiman proto generate <files.proto...> --out <pkg_dir> [--pkg <name>] [--import-path <dir>] [--check] [--emit-descriptors]
```

- **Reconciliation with `std/grpc_ipc/protobuf.cm`:** Rather than introducing a second wire library, generated codecs import and call the already-landed, dual-engine-verified `std/grpc_ipc/protobuf.cm` (`proto_encode_varint64`, `proto_decode_varint64`, `proto_encode_varint_i64`, `proto_decode_varint_i64`, `proto_zigzag32/64`, `proto_unzigzag32/64`, `proto_encode_fixed32/64`, `proto_decode_fixed32/64`, `proto_encode_tag`, `proto_decode_tag`, `proto_decode_len_span`, `proto_span_slice`, `proto_decode_str`, `proto_skip_field`, `proto_enter_submessage`), extended in place with `float`/`double` IEEE-754 bit helpers (`float_bits` / `float_from_bits`) and sorted `map<K, V>` helpers.
- **Deterministic Drift Gate (`--check`):** Emits canonical tag-sorted `.cm` modules with `// @generated by caiman proto generate — DO NOT EDIT` on line 1 ([SIZE_LINTS.md](../spec/SIZE_LINTS.md) line 23), LF endings, zero timestamps, and zero host paths. `--check` fails CI (`exit 1`) if checked-in `.cm` output differs by a single byte across `aarch64-macos`, `aarch64-linux-gnu`, `x86_64-linux-gnu`, or `x86_64-windows-gnu`.
- **Automatic File Sharding:** Even though `@generated` files are exempt from warning noise, `proto_gen.rs` strictly enforces `<= 45` lines/fn, `<= 3` nesting, `<= 6` params, and shards output across `<pkg_dir>/caiman.toml`, `<schema>_types.cm`, `<schema>_codec.cm`, and `<schema>_grpc.cm` (`<= 380` lines/file).

### 3.2 `proto3` Type Mapping, `[(caiman.classified) = true]`, and `PV-1` Fast Paths

| `proto3` Construct | Generated Caiman Type | C ABI Representation (`--from-mir`) | Wire & Security Rule |
|---|---|---|---|
| `int32`, `sint32`, `sfixed32`, `uint32`, `fixed32` | `Int` (range-checked to 32-bit on encode/decode) | `int64_t` scalar (`8 B`, `0` alloc) | `proto_decode_varint_i64` / `proto_unzigzag32` / `proto_decode_fixed32` |
| `int64`, `sint64`, `sfixed64` | `Int` | `int64_t` scalar (`8 B`, `0` alloc) | 10-byte two's-complement / ZigZag `(hi, lo)` split |
| `uint64`, `fixed64` | `UInt64` (or `ProtoU64 { hi: Int, lo: Int }` on L3 surface) | `uint64_t` / two `int64_t` fields (`0` alloc) | Rejects 10th varint byte `> 1` (`ProtoError::Overflow`) |
| `bool` | `Bool` | `uint8_t` (`1 B`, `0` alloc) | Varint `0` -> `false`, non-zero varint -> `true` |
| `double`, `float` | `Float` | `double` (`8 B` IEEE-754, canonical NaN) | `proto_decode_fixed64` / `fixed32` -> `float_from_bits` |
| `string` | `Str` | Refcounted/arena UTF-8 header + bytes | Validated UTF-8 (`proto_decode_str` -> `Err(InvalidUtf8)` on bad sequence) |
| `bytes` | `Bytes` (or zero-copy `Slice` view in `*_View` structs) | `rt_bytes_t*` (`bytes_new_in(rpc_arena, len)`) | Bounded by `max_msg_bytes` before allocation (`G1`) |
| `string f [(caiman.classified) = true]` | `Classified[Str]` | Erased at runtime (`0 B` wrapper overhead!) | Wrapped via `classify(...)` inside decoder; listed in `caiman.toml` `classified_fields` |
| `bytes f [(caiman.classified) = true]` | `Classified[Bytes]` | Erased `rt_bytes_t*` (`0 B` overhead) | `print`, `==`, `obs` log rejected at compile time (`E0406` / `E1401`) |
| `int64 f [(caiman.classified) = true]` | `Classified[Int]` | Erased `int64_t` (`0 B` overhead) | Outbound encode requires `Channel[RevealEntry]` audit witness |
| `enum Status { UNSPEC = 0; ... }` | `enum Status { Unspec, ..., Unknown(Int) }` | Flat C `struct { int32_t tag; int64_t payload; }` (`16 B`, unboxed) | Preserves open-enum unknown wire numbers per `proto3` spec |
| `oneof choice { A a = 2; B b = 3; }` | `enum ChoiceOneof { Unset, A(A), B(B) }` | Unboxed tagged union (`DECISIONS 103.26`, `0` heap boxing) | Last-tag-on-wire wins; compiles to flat C `switch` |
| `optional T f` / message field | `Option[T]` | Unboxed `Option` tag + inline value (or boxed handle on recursion) | Cycle detector inserts arena indirection only on recursive message SCCs |
| `repeated T` / `map<K, V>` | `Vec[T]` / `Vec[FieldMapEntry]` (sorted on encode) | Contiguous growable slab in `rpc_arena` | Accepts both packed (`wt=2`) and unpacked (`wt=0/1/5`); deterministic key sort on encode |

#### Custom Caiman Options (`caiman/options.proto`, Bundled in `proto_gen.rs`)

- **`[(caiman.classified) = true]`:** Valid on `string`, `bytes`, `int32`, `int64` (`P0009` compile error if placed on a `map` key or routing enum). In `<schema>_codec.cm`, the generated decoder wraps decoded bytes/strings directly in `classify(val)` before constructing the struct, and `proto_gen.rs` emits `classified_fields = ["HoldReq.buyer_email", ...]` in `<pkg_dir>/caiman.toml` so `caiman --audit` ([LANG_AUDIT.md](../spec/LANG_AUDIT.md)) verifies end-to-end classification coverage. Outbound encoding of a message containing classified fields generates `hold_req_encode_audited(msg: borrow HoldReq, audit: Channel[RevealEntry], principal: Int, reason: Int, out: var Bytes): Result[ProtoEncodeError, Unit] with Suspend` (gating wire egress on `__cls_audit_send` acceptance, [STD_CLASSIFIED.md](../spec/STD_CLASSIFIED.md)).
- **`option (caiman.idempotent) = true;` on `rpc`:** Emits a `pub idempotent fn <method>_read_witness(): IdempotentReadWitness` helper in `<schema>_grpc.cm`, unlocking `grpc_pool_call_unary_hedged` and `std/resilience` retries for read-only RPCs while omitting it for mutating RPCs.
- **Exploiting `PV-1` (`B-2288`, [PRAGMATIC_VERIFICATION_SPEC.md](PRAGMATIC_VERIFICATION_SPEC.md) §2):** Generated field-decode loops emit a coalesced `if pos + 16 <= end { ... }` fast-path guard for 1-to-2-byte tags followed by fixed-width or short varint fields so `mir_opt::eliminate_checks` eliminates inner `Check(Bounds)` branches, falling back to the byte-exact total helper on the final `< 16` tail bytes.

### 3.3 Concrete Worked Example: `.proto` Input to Generated `.cm` Surface

**Input (`proto/ticket.proto`):**
```protobuf
syntax = "proto3";
package orders.v1;
import "caiman/options.proto";

message HoldReq {
  int64 section_id = 1;
  int32 seat_count = 2;
  string buyer_email = 3 [(caiman.classified) = true];
  bytes idem_key = 4;
}

message HoldResp {
  int64 hold_id = 1;
  int64 fencing_epoch = 2;
  oneof outcome {
    int64 expires_unix_ms = 3;
    string waitlist_token = 4;
  }
}

message WatchReq { int64 event_id = 1; }
message SectionDelta { int64 section_id = 1; int32 available = 2; }

service TicketService {
  rpc HoldSeats(HoldReq) returns (HoldResp);
  rpc GetHoldStatus(HoldReq) returns (HoldResp) { option (caiman.idempotent) = true; }
  rpc WatchAvailability(WatchReq) returns (stream SectionDelta);
  rpc UploadSeatBatch(stream HoldReq) returns (HoldResp);
  rpc LiveAllocationSync(stream HoldReq) returns (stream SectionDelta);
}
```

**Generated `<out>/ticket_types.cm` & `<out>/ticket_grpc.cm` (Excerpt):**
```caiman
// @generated by caiman proto generate — DO NOT EDIT
import std.classified;
import std.grpc_ipc.protobuf;
import std.grpc_net.status;
import std.grpc_net.streaming;
import std.grpc_net.client_pool;
import std.resilience.types;

pub enum HoldRespOutcome {
    Unset,
    ExpiresUnixMs(Int),
    WaitlistToken(Str),
}

pub struct HoldReq {
    pub section_id: Int,
    pub seat_count: Int,
    pub buyer_email: Classified[Str],
    pub idem_key: Bytes,
}

pub struct HoldResp {
    pub hold_id: Int,
    pub fencing_epoch: Int,
    pub outcome: HoldRespOutcome,
}

/// Server port ready for `@wire` dependency injection (`D2`) and mock/loopback testing.
pub trait TicketService[E: Error] {
    fn hold_seats(self: borrow Self, ctx: borrow Context, req: borrow HoldReq): Result[E, HoldResp] with Suspend, Clock;
    fn get_hold_status(self: borrow Self, ctx: borrow Context, req: borrow HoldReq): Result[E, HoldResp] with Suspend, Clock;
    fn watch_availability(
        self: borrow Self, ctx: borrow Context, req: borrow WatchReq, tx: var GrpcServerSendStream[SectionDelta]
    ): Result[E, GrpcStreamSummary] with Suspend, Clock;
    fn upload_seat_batch(
        self: borrow Self, ctx: borrow Context, rx: var GrpcServerRecvStream[HoldReq]
    ): Result[E, HoldResp] with Suspend, Clock;
    fn live_allocation_sync(
        self: borrow Self, ctx: borrow Context, rx: var GrpcServerRecvStream[HoldReq], tx: var GrpcServerSendStream[SectionDelta]
    ): Result[E, GrpcStreamSummary] with Suspend, Clock;
}

/// Typed gRPC client operating over either `GrpcChannelPool` (production TLS) or `GrpcLoopback` (`--seed` zero-socket sim).
/// Maps wire/transport `GrpcNetError` into the caller's `AppError` via `Convert[GrpcNetError, AppError]`.
pub struct TicketClient { endpoint: GrpcEndpoint, audit_ch: Channel[RevealEntry], principal_id: Int }

pub fn hold_seats(
    self: borrow TicketClient,
    ctx: borrow Context,
    req: borrow HoldReq
): Result[AppError, HoldResp] with Net, Suspend, Clock, Foreign[Tls];

pub idempotent fn get_hold_status_witness(): IdempotentReadWitness;

pub fn get_hold_status_hedged(
    self: borrow TicketClient,
    ctx: borrow Context,
    req: borrow HoldReq,
    stagger_ms: Int
): Result[AppError, HoldResp] with Net, Suspend, Spawn, Clock, Foreign[Tls];

/// Zero-socket deterministic `--seed` loopback constructor (`--engine both`, `0` `@foreign` calls executed):
/// runs full `protobuf.cm` + `grpc_wire.cm` + `std/h2/fsm.cm` + `D3` 5-phase middleware in memory!
pub fn ticket_client_loopback[S: TicketService[E], E: Error](
    svc: borrow S,
    sim: GrpcLoopbackSimConfig,
    audit_ch: Channel[RevealEntry]
): TicketClient;
```

---

## 4. Declarative Supervision Trees & Elastic Kubernetes Discovery for `std/actor_mesh`

### 4.1 Supervision Policies, Jittered Backoff, and Poison-Message DLQ (`std/actor_mesh/supervisor.cm`)

`std/actor_mesh/supervisor.cm` (`layer = 2`, `0` `@foreign`, runnable on `--engine both`) wraps `ActorHost` (`std/actor_mesh/host.cm`) and local service actors in deterministic OTP-style supervision hierarchies without adding syntax or runtime exceptions:

```caiman
pub enum SupervisionStrategy {
    OneForOne,      // Restart only the faulted child actor
    RestForOne,     // Stop children started after the faulted child (LIFO), restart faulted + suffix (FIFO)
}

pub struct SupervisorPolicy {
    pub strategy: SupervisionStrategy,
    pub max_restarts: Int,          // default: 5 restarts allowed within `window_ms`
    pub window_ms: Int,             // default: 10_000 ms sliding intensity window
    pub min_backoff_ms: Int,        // default: 25 ms initial restart delay
    pub max_backoff_ms: Int,        // default: 2_000 ms exponential cap
    pub jitter_ppm: Int,            // default: 200_000 (+/- 20% deterministic seeded jitter, 0 Float)
    pub dlq_max_deliveries: Int,    // default: 3 faults on identical envelope -> quarantine to DLQ
}

pub struct DlqQuarantineRecord {
    pub slot_id: Int,
    pub slot_epoch: Int,
    pub child_id: Int,
    pub env_fingerprint_ch64: Int,
    pub attempts: Int,
    pub quarantined_at_ms: Int,
    pub reason_code: Int,
    pub audit_sha256: Bytes,        // 32-byte CAIMAUD1 chain digest (0 unwrapped Classified[T] bytes)
    pub raw_camf_envelope: Bytes,   // Original CAMF frame for offline operator replay/inspection
}

pub enum SupervisorError {
    IntensityExceeded { child_id: Int, restarts: Int, window_ms: Int },
    PoisonQuarantined { env_hash: Int, attempts: Int },
    DlqSinkRefused,
    InvalidPolicy,
    ShuttingDown,
}
impl Error for SupervisorError { code: "E_ACTOR_SUP", retryable: false, personal: false }

pub fn actor_sup_policy_default(): SupervisorPolicy;

pub fn actor_sup_backoff_ms(attempt: Int, min_ms: Int, max_ms: Int, jitter_ppm: Int, seed_step: Int): Int;

pub fn actor_sup_spawn(
    policy: SupervisorPolicy,
    children: borrow Vec[SupervisedChildSpec],
    dlq_sink: Channel[DlqQuarantineRecord],
    audit_sink: Channel[AuditCmd],
    drain: borrow DrainWatch
): Result[SupervisorError, ActorSupervisor] with Spawn, Suspend, Clock;
```

#### Supervision & Poison-Message Mechanics

1. **`OneForOne` vs. `RestForOne` Ordering:**
   - Children register in topological dependency order `[C_0, C_1, ..., C_{k-1}]`. Each child keeps its bounded `Channel[MeshEnvelope]` (`cap = 256`, `Fail` policy -> `MeshError::Overloaded`) owned by the supervisor so callers' handles remain valid across restarts while the child riverflow's mutable state is reconstructed cleanly from its latest `CMSNAP01` snapshot + `broker/s1` `ledger.ev1[slot_id]` WAL tail (`< 30 ms`).
   - Under `RestForOne`, if `C_i` faults, the supervisor cancels `[C_{k-1}, ..., C_{i+1}]` in reverse LIFO order (waiting for `on_unwind` cleanup), sleeps `actor_sup_backoff_ms` via the runtime O(log n) timer heap, and respawns `[C_i, C_{i+1}, ..., C_{k-1}]` in forward FIFO order.
2. **Overflow-Safe Jittered Backoff & Intensity Escalation:**
   - `actor_sup_backoff_ms` computes `base = min(max_ms, min_ms << min(attempt, 16))` using 100% integer `ppm` math (`0` `Float`) plus deterministic `--seed`-reproducible jitter in `[-jitter_ppm, +jitter_ppm]`.
   - Restart timestamps live in a pre-allocated fixed ring buffer of size `max_restarts` (`0` steady-state allocations). If `(now_ms - ring[oldest]) <= window_ms` when a `(max_restarts + 1)`-th fault arrives, the supervisor stops restarting, calls `lease_release` on any owned `std/actor_mesh` slots (so a healthy peer pod acquires `epoch + 1` in `< 50 ms`), logs a `CAIMAUD1` audit event, and escalates `Err(SupervisorError::IntensityExceeded)` to its parent supervisor (or triggers pod readiness withdrawal + clean exit if at root).
3. **Poison-Message Quarantine to DLQ (`dlq_max_deliveries = 3`):**
   - Each supervised child owns a 512-byte open-addressed `_PoisonTracker` (`32` slots x `16 B`: `[env_hash_ch64: 8 B | fail_count: 4 B | last_ms: 4 B]`) living in the **supervisor's** frame so it survives child crashes.
   - Before dispatching `env` (`fingerprint = ch64(env.idem_key || env.body)`), the supervisor sets `in_flight_hash = fingerprint`. On normal `Ok` or expected domain `Err`, the entry is cleared. If the child riverflow panics/traps or returns `MeshFault::CorruptEnvelope`, `fail_count` increments.
   - Once `fail_count >= policy.dlq_max_deliveries` (`3`), the supervisor refuses to deliver `env` again:
     1. Appends a `CAIMAUD1` SHA-256 audit entry (`AuAction::Outcome`, zero unwrapped `Classified[T]` fields, matching [STD_WORKFLOW.md](../spec/STD_WORKFLOW.md) §5).
     2. Emits `DlqQuarantineRecord` to `dlq_sink` (`Block` or fail-closed `Fail` policy; if `dlq_sink` is full under `Fail`, pauses slot intake rather than silently dropping the poison envelope, [FAILURE_MODEL.md](FAILURE_MODEL.md) rule 5).
     3. Answers any waiting caller `reply` channel with `mesh_reply_encode_err(MeshError::PoisonQuarantined)` and resumes processing subsequent healthy messages in the mailbox.

### 4.2 Elastic Kubernetes Headless Service Discovery & `1 -> 3 -> 10 -> 3` Quorum Rebalancing

```mermaid
sequenceDiagram
    participant HPA as Kubernetes HPA + CoreDNS
    participant Disc as mesh_dns_watch (std/dns SRV+A/AAAA)
    participant Old as Current Owner Pod (epoch e)
    participant Lease as 3 Fixed Lease Voters (std/lease)
    participant New as New Target Pod (HRW argmax)
    participant Brk as broker/s1 ledger.ev1[slot]
    HPA->>Disc: Scale 3 -> 10 pods (SRV endpoints updated)
    Disc->>Old: Watch[MeshTopology] gen g+1 (after 1000 ms stabilization)
    Note over Old,New: HRW reassigns ~256/(N) slots; paced <= 8 slots / 100 ms
    Old->>Brk: Flush CMSNAP01 checkpoint (epoch e)
    Old->>Lease: lease_release("slot/42", epoch e)
    Old->>New: CAMF_KIND_HANDOFF_PREP (slot 42, prev_epoch e, snap_offset)
    New->>Lease: lease_acquire("slot/42") -> granted epoch e+1 (2-of-3 quorum)
    New->>Brk: Replay CMSNAP01 + tail (< 30 ms) + write FenceBarrier(epoch e+1)
    New-->>Old: Gossip slot 42 owned at epoch e+1 (total handoff < 45 ms)
```

#### Exact Discovery & Rebalancer Signatures (`std/actor_mesh/discovery.cm`, `rebalance.cm`)

```caiman
pub struct PeerEndpoint {
    pub node_id: Int,               // ch64(canonical_target_fqdn + ":" + int_str(port))
    pub host: Str,                  // Resolved IPv6 or IPv4 literal
    pub fqdn: Str,                  // SAN-verified pod FQDN (e.g. pod-2.actor-shards.ns.svc.cluster.local)
    pub port: Int,
    pub draining: Bool,
}

pub struct MeshTopology {
    pub generation: Int,
    pub observed_at_ms: Int,
    pub self_node_id: Int,
    pub active_peers: Vec[PeerEndpoint],
    pub draining_peers: Vec[PeerEndpoint],
}

pub struct MeshDnsDiscoveryConfig {
    pub headless_srv_name: Str,     // e.g. "_caiman-mesh._tcp.actor-shards.mesh.svc.cluster.local"
    pub fallback_host_name: Str,    // e.g. "actor-shards.mesh.svc.cluster.local"
    pub default_port: Int,          // used when A/AAAA fallback is taken
    pub poll_interval_ms: Int,      // default: 1_000 ms (clamped 250..10_000 ms)
    pub dns_timeout_ms: Int,        // default: 1_500 ms (Stage-F3 tier in std/dns/resolve.cm)
    pub stabilization_ms: Int,      // default: 1_000 ms dampen window for K8s EndpointSlice propagation
    pub max_handoffs_per_wave: Int, // default: 8 slots per 100 ms per pod
}

pub fn mesh_hrw_owner(slot_id: Int, active_peers: borrow Vec[PeerEndpoint]): Option[Int];

pub fn mesh_hrw_ranked_owners(slot_id: Int, active_peers: borrow Vec[PeerEndpoint], out_top3: var Vec[Int]);

pub fn mesh_dns_watch_spawn(
    cfg: MeshDnsDiscoveryConfig,
    self_node_id: Int,
    topo_watch: var WatchSender[MeshTopology],
    drain: borrow DrainWatch
): Result[DnsError, RiverflowHandle] with Spawn, Suspend, Clock, Foreign[Dns];
```

#### Why Elastic `1 -> 3 -> 10 -> 3` Scaling Guarantees `<= 2.5 s` Failover and `0` Split-Brain

1. **Strict Separation of Fixed Quorum Voters (`3`) and Elastic Lease Workers (`1..64`):**
   - Split-brain in dynamic clusters arises when autoscaling mutates the quorum voter set without joint consensus. In Caiman, the **3 lease voters** (`std/lease`, hosted on the pinned 3-pod `broker-s1` StatefulSet) are **fixed** (`quorum = 2 of 3`).
   - The `actor-shards` pods scaled by Kubernetes HPA (`1 -> 3 -> 10 -> 3`) are **stateless-compute lease holders**, never quorum voters. Any two lease grants for `slot/<n>` must intersect at `>= 1` durable voter log (`I1` of [STD_LEASE.md](../spec/STD_LEASE.md)), so `epoch` is strictly total-ordered across arbitrary HPA churn.
   - Combined with the 3 independent fences already proven in `std/actor_mesh/failover.cm` (`SelfFence` at `t_send + 1880 ms`, `broker/s1` `INVALID_PRODUCER_EPOCH = 47` with eager `FenceBarrier` on takeover, and Postgres `pg_fenced_tx` `PgError::Fenced`), **split-brain double-writes are impossible (`0` across all schedules)**.
2. **Headless Service DNS Polling + `Watch[MeshTopology]` (`discovery.cm`):**
   - Every `poll_interval_ms` (`1,000 ms`), the discovery riverflow queries `dns_lookup_srv(cfg.headless_srv_name, 1500)` (`std/dns/resolve.cm`, bypassing cached TTL on periodic watch ticks so scale events appear within `1` poll cycle), resolving each `SrvRecord.target` via `dns_lookup_aaaa` / `dns_lookup_a` (or falling back directly to `dns_resolve_host(cfg.fallback_host_name, cfg.default_port, 1500)` when `SRV` records are absent).
   - Endpoints are sorted canonically by `node_id = ch64(fqdn || ":" || port)`. Before a newly seen pod enters `active_peers`, `std/actor_mesh/transport/` completes an mTLS 1.3 handshake verifying its SPIFFE `GEN_URI` SAN (`std/acl`) and observes it stable across `stabilization_ms` (`1,000 ms`). Changes publish a new `MeshTopology` generation to `Watch[MeshTopology]`.
3. **Minimal-Movement Rendezvous (`HRW`) Rebalancing & Tiered Backup Takeover (`rebalance.cm`):**
   - `mesh_hrw_owner(slot_id, active_peers)` picks `argmax_{p in active_peers} ch64(slot_be8 || p.node_id_be8)`. Scaling `1 -> 3` moves `171` slots once (`~85` to pod 2, `~86` to pod 3); scaling `3 -> 10` moves only the `~179` slots mathematically owed to pods `4..10` with **zero slot movement among pods `1..3`**.
   - **Cooperative Scale-Up (`1 -> 3 -> 10`) & Graceful Scale-Down (`10 -> 3` via `SIGTERM`):** Current owner flushes `CMSNAP01`, calls `lease_release`, and sends `CAMF_KIND_HANDOFF_PREP = 9` (`<= 8` slots per `100 ms` wave). Target pod acquires `epoch + 1` immediately (`0 ms` TTL wait), replays `CMSNAP01` + empty/short WAL tail + writes `FenceBarrier` in **`< 45 ms`** per slot (`p99 < 50 ms`). During the brief handoff window, callers receiving `MeshError::NotOwner(target_id, epoch)` retry transparently with their 16-byte `idem_key`.
   - **Unclean Pod Kill (`SIGKILL` / Node Loss during `10 -> 3`):** Voter lease expires at `TTL * (1 + rho) = 2,020 ms`. Using `mesh_hrw_ranked_owners`, the rank-1 surviving HRW owner attempts `lease_acquire` at `+0 ms` (rank-2 at `+40 ms`, rank-3 at `+80 ms`, eliminating 10-pod thundering-herd contention!), replays `CMSNAP01` + tail (`< 30 ms`), and writes `FenceBarrier`. Total slot unavailability is **`<= 2,150 ms` typical / `<= 2,500 ms` (`2.5 s`) hard p99 ceiling**, even when multiple pods vanish simultaneously.

---

## 5. C Memory & ABI Layout, Core Guarantees (`G1..G8`), and Failure Modes

### 5.1 C Memory & ABI Footprint Table (`--from-mir`, `C via gcc -O2`, Zero Boxing, Zero GC)

| Runtime / Library Structure | Exact C / Flat-Buffer Layout | Steady-State Size | Allocation & Lifetime Discipline |
|---|---|---|---|
| **Suspended Stream / Actor Riverflow** | Compiler-generated state-machine frame (`rt_frame_hdr` `32 B` + locals) | `~192–384 B` | Allocated once on `spawn`, freed on exit/unwind (`0` OS thread stack). |
| **`std/h2/fsm.cm` Connection Table** | `136 B` header (`_HDR_BYTES`) + `256 x 32 B` open-addressed stream slots (`_SLOT_BYTES`) | `8,328 B` / conn | Single flat `Bytes` per H2 connection; `0` per-stream `malloc` on open/close. |
| **HPACK Dynamic Ring (`std/h2/hpack.cm`)** | Fixed metadata ring + `4,096 B` circular byte buffer (`SETTINGS_HEADER_TABLE_SIZE`) | `4,608 B` / dir | `O(1)` tail-pointer eviction; `0` heap compaction or per-header allocations. |
| **`H2ResetBucket` (`CVE-2023-44487`)** | `struct { int64_t tokens_milli, last_ms, burst_milli, rate_ms, cancels; }` | `40 B` / conn | Inline inside `_h2_conn_driver` stack frame (`0` heap allocs). |
| **TLS 1.3 Session (`std/tls/cm_tls.c`)** | `SSL*` + two `BIO_s_mem`: `HighThroughput` retains `~36 KiB`; `ManyIdle` shrinks to `~6–8 KiB` | `6–36 KiB` / conn | Tracked precisely by `tls_heap_bytes_live()` and `tls_sessions_live() == 0` on drain. |
| **Per-RPC Lexical `arena`** | Bump slab `arena rpc_arena budget 65536 { ... }` (grows only up to `max_msg_bytes`) | `4–64 KiB` (reused) | `bytes_new_in(rpc_arena, n)` bumps pointer in `O(1)`; `ArenaEnd` pops in `O(1)`. |
| **Generated `proto3` `oneof` / DTO** | C `struct` of scalars/views + unboxed `struct { int32_t tag; union/fields; }` (`Classified` erased) | `16–128 B` stack | `0` pointer boxing (`DECISIONS 103.26`), `0` `Classified[T]` runtime header bytes. |
| **Supervisor `_PoisonTracker` + Ring** | `32 x 16 B` open-addressed fault hash table (`512 B`) + `5 x 8 B` timestamp ring (`40 B`) | `552 B` / actor | Pre-allocated in supervisor frame; survives child crashes with `0` steady-state allocs. |
| **`MeshDirectory` + HRW Table** | `256` slots x `32 B` `(owner_id, epoch, valid_until_ms, flags)` | `8,192 B` / pod | Monotonic in-place updates; `0` allocations per `mesh_ask` or gossip tick. |

### 5.2 Core Guarantee Mapping ([ARCHITECTURE.md](ARCHITECTURE.md) §4 `G1..G8`)

| Guarantee | Enforcement Mechanism in `D4` | Compile-Fail / Audit Evidence |
|---|---|---|
| **`G1` Memory Safety** | Zero `@foreign` in `std/h2_server`, `std/grpc_net`, `caiman proto` output, `supervisor.cm`, `rebalance.cm`; lexical `arena` escape check (`E0106`); linear `TlsSession`/`Conn` close check (`E0107`); `PV-1` sound bounds guards. | `caiman --audit` (`0` foreign rows outside `std/tls` & `std/dns`); ASan+UBSan+LSan `live_allocs == 0`. |
| **`G2` Isolation (No Data Races)** | Single-thread-per-pod reactor (`A8`); non-`Send` `TlsSession` stays inside `_h2_conn_driver` (`E0201` if sent across channels); actors share state strictly via bounded `Channel[MeshEnvelope]`. | Compile-fail test sending `TlsSession` or mutable `Bytes` across `spawn` (`E0201` / `E0102`). |
| **`G3` Effect Honesty** | Every network/TLS/DNS/timer/spawn signature declares exact `with Net, Suspend, Spawn, Clock, Foreign[Tls\|Dns]` rows; pure codecs and HRW placement have empty `[]` effect rows. | Compile-fail calling `hold_seats` from pure function (`E0301`); `--audit` effect call graph. |
| **`G4` Failure Discipline** | Error-first `Result[E, T]` on every fallible API; `0` panics on malformed wire bytes (`ProtoError`, `H2Error`, `GrpcNetError`, `CamfError`); must-use `Result` check. | 10,000-seed wire mutation fuzzer (`0` aborts); compile-fail on ignored `grpc_server_send` (`E0401`). |
| **`G5` Type & Privacy Discipline** | `[(caiman.classified) = true]` emits `Classified[T]` (`E0406` on `print`/`obs`, `E1401` on raw string concat); `GrpcSafeStatus` is `opaque` (`E0706`); `grpc_pool_call_unary_hedged` requires `IdempotentReadWitness` (`E0408`/`E0706`). | Compile-fail tests logging `HoldReq.buyer_email` (`E0406`), forging `GrpcSafeStatus` (`E0706`), or hedging `hold_seats` (`E0706`). |
| **`G6` Package Boundaries** | Explicit DAG layering (`h2` L2 -> `h2_server` L3 -> `grpc_net` L4; `actor_mesh` L2 -> `actor_mesh_transport` L3); `caiman.toml` `classified_fields` and `opaque` firewalls. | `caiman --lint-deny` & `pkg.rs` layer acyclic check (`E1504`). |
| **`G7` Cancellation & Termination** | `D1` `Context` deadline + `RST_STREAM` cancels stream riverflows at `Suspend` checkpoints; bounded loops on HPACK, varints (`<= 10 B`), proto depth (`<= 64`), and DNS pointers (`<= 128`). | Seeded mid-stream `RST_STREAM` + `SIGTERM` tests verifying linear `on_unwind` permit/tx release. |
| **`G8` Execution Target Seam** | Pure-Caiman codecs (`protobuf.cm`, `std/h2`, `caiman proto` output, `supervisor.cm`) compile cleanly to `wasm32` and C11 without OS headers. | Dual-engine (`--engine both`) parity + `wasm32` check gate on generated `.cm` codecs. |

### 5.3 Failure Modes Matrix ([FAILURE_MODEL.md](FAILURE_MODEL.md) Categories `1..18`)

| Category (`FAILURE_MODEL.md`) | Concrete Network / gRPC / Mesh Fault | Representation | Handler & Default Fail-Closed Policy |
|---|---|---|---|
| **1. Expected Domain Error** | Seat section sold out | `Result[AppError, HoldResp]` | Mapped via `GrpcSafeStatus` (`FailedPrecondition` `9`), `0` PII in `grpc-message`. |
| **2. Transient External** | Peer `GOAWAY(NO_ERROR)` or TCP reset before stream processed | `GrpcNetError::Status(Unavailable, _)` (`retryable: true`) | `GrpcChannelPool` retries unprocessed stream on warm peer connection **only** when `IdempotentReadWitness` or `idem_key` is present. |
| **3. Permanent External** | mTLS SPIFFE URI mismatch or expired X.509 cert | `H2ServerError::PeerCertUnauthorized` / `TlsVerifyFailed` | Close connection immediately; trip `CircuitBreaker` on client; never downgrade to plaintext. |
| **4. Deadline Exceeded** | `ctx.remaining_ns() <= 0` or `grpc-timeout` expires | `GrpcNetError::DeadlineExceeded` (`GrpcStatus::DeadlineExceeded` `4`) | Cancel stream riverflow (`G7`), emit `RST_STREAM(CANCEL)` / status `4`, unwind arena & DB tx. |
| **5. Cancellation** | Client sends `RST_STREAM` or pod receives `SIGTERM` | `CancelReason::{PeerReset, ServerDrain}` signal | Immediate cooperative unwind; two-phase `PING`/`GOAWAY` drains healthy streams `<= 25 s`. |
| **6 / 17. Resource Exhaustion & Overload** | `stream_permits` empty, actor mailbox (`256`) full, or `RapidReset` storm | `GrpcStatus::ResourceExhausted` (`8`) / `GOAWAY(ENHANCE_YOUR_CALM)` | Shed load in `O(1)` (`0` allocs) with `x-retry-after-ms`; sever Rapid Reset attacker socket while preserving healthy peers. |
| **8 / 10. Bug or Corrupt Message** | Actor handler invariant failure on malformed business payload | `_PoisonTracker` count `1 -> 2 -> 3` | Backoff restart (`OneForOne`/`RestForOne`); on 3rd fault, seal `CAIMAUD1` SHA-256 digest + quarantine to `dlq_sink` (`PoisonQuarantined`). |
| **12. Node Loss / CAP Split** | HPA `10 -> 3` scale-down or `2-vs-1` network partition | `LeaseError::NoQuorum` / `MeshError::Fenced` | Minority self-fences at `1,880 ms`; surviving HRW rank-1 pod acquires `epoch + 1` at `2,020 ms`, replays `CMSNAP01` + `FenceBarrier` (`<= 2.5 s`). |
| **14. Compliance Failure** | `Channel[RevealEntry]` audit sink full during classified proto encode, or `dlq_sink` full | `Err(AuditFail::Refused)` / `Err(SupervisorError::DlqSinkRefused)` | **Fail closed**: refuse wire egress of `Classified[T]` payload; pause actor intake rather than dropping poison message un-audited. |

---

## 6. `--seed` Deterministic Simulation, Pre-Registered Budgets, and Reversal Triggers

### 6.1 Four-Suite Deterministic `--seed` Simulation Strategy (`--engine both` & Sanitized C)

Every protocol state machine is decoupled from raw OS descriptors behind channel/buffer ports so `caiman test --seed N --test-clock` explores adversarial interleavings deterministically with identical `trace-hash:` across interpreter and C (`ASan+UBSan+LSan`, `detect_leaks=1`):

1. **Suite S1 — Rapid Reset (`CVE-2023-44487`) & Flow-Control Starvation (`200` seeds):** Injects `10,000` interleaved `HEADERS + RST_STREAM` pairs (both same-read-batch and cross-yield `1..100 ms` delays) mixed with `64` slow-consumer legitimate server-streaming RPCs (`send_window == 0`). Asserts: active riverflows never exceed `max_streams_per_conn` (`128`), attacker connection receives `GOAWAY(ENHANCE_YOUR_CALM)` at the exact deterministic token boundary, legitimate streams complete with `0` frame corruption, and `live_allocs == 0`.
2. **Suite S2 — 4-Shape gRPC Wire, `D1` Deadline, & `D3` Middleware Loopback (`200` seeds):** Exercises generated `TicketClient` <-> `TicketService` over `ticket_client_loopback` across 1-byte to 16 KiB TCP/BIO chunk splits, mid-stream `RST_STREAM`, cascading `grpc-timeout` expiry (`100 ms -> 40 ms -> 0 ms`), `Classified[Str]` audit-channel full refusal (`Fail` channel -> `0` wire bytes emitted), and hedged-read primary stall + unwind.
3. **Suite S3 — `caiman proto` Golden Vector & 10,000-Seed Wire Mutation Fuzzer:** Verifies byte-for-byte wire identity against embedded `protoc` golden vectors (all proto3 scalars, negative `int64`, `oneof` last-wins, packed/unpacked `repeated`, `map<K,V>`, unknown field skipping) plus `10,000` seeded corruptions (11-byte varints, depth-65 nesting bombs, wire types `3/4/6/7`, truncated length-delimited slices, invalid UTF-8) asserting `0` panics.
4. **Suite S4 — Elastic HPA `1 -> 3 -> 10 -> 3` + CAP `2-vs-1` + Poison-Pill Chaos (`200` seeds):** Extends `std/actor_mesh/failover.cm` to simulate dynamic DNS topology transitions `1 -> 3 -> 10 -> 3` interleaved with `SIGKILL` of 3 pods simultaneously, `2-vs-1` voter partitions, `32,767 -> 32,768` Kafka `producerEpoch` rollover, `RestForOne` child crashes, and `50` poison envelopes. Asserts: **`0` split-brain double-writes**, **`100%` poison quarantine at attempt `3`** with valid `CAIMAUD1` SHA-256 chain, graceful scale-down slot handoff `p99 <= 50 ms`, and hard-kill slot unavailability `p99 <= 2,500 ms`.

### 6.2 Pre-Registered Performance Predictions & Reversal Triggers (`DECISIONS 62.3, 73.1, 87.2, 103.54`)

All budgets below are **set before start** and registered in `bench/primitives/predictions.json` prior to measurement. Cross-language comparisons against idiomatic Rust (`tonic` + `prost` + `rustls`/`openssl`) and Go (`grpc-go` + `protobuf`) wait for native `x86_64-linux-gnu` (`Item P4`, `DECISIONS 118.64`/`118.65`), reporting paired ratios, bootstrap confidence intervals, compiler SHA, `C via gcc -O2` flags, and host metadata—never "faster than Rust" (`DECISIONS 62.3`):

| Budget ID | Workload | Blocking Threshold (Set Before Start) | Pre-Run Prediction & Credence | Reversal Trigger |
|---|---|---|---|---|
| **`P-N1`** | Unary gRPC (`64 B` req/resp, 64 multiplexed streams over 4 TLS 1.3 conns, native `x86_64-linux-gnu`) | Steady-state heap allocs outside `rpc_arena` `<= 2 / RPC`; `live_allocs == 0` post-drain; `0` unbounded RSS growth over `10^6` RPCs. | Competitive with Go `grpc-go` and within `1.0x–1.25x` CPU instructions/RPC of Rust `tonic` using lower idle per-stream memory (judgement, credence `65%`). | **R-N1:** If `std/h2_server` misses RFC 9113 `h2spec` conformance or regresses `> 15%` CPU instructions/RPC vs. an `nghttp2` memory-session spike after one profile pass ([DX_WASM_H2_GRPC_ROADMAP.md](../plans/DX_WASM_H2_GRPC_ROADMAP.md) §4), wrap MIT `nghttp2` behind memory BIOs while keeping `protobuf.cm`, `caiman proto`, and `std/grpc_net` in pure Caiman. |
| **`P-N2`** | `caiman proto` generated decode + encode (`4 KiB` nested message with `oneof` + `packed repeated` + `Classified[Str]`) | `0` `@foreign` calls; `<= 1` bump-arena reset per RPC; `>= 60%` of inner field `Check(Bounds)` eliminated by `PV-1` (`mir_opt`). | `< 4,500` instructions per `4 KiB` round-trip under `C via gcc -O2` (cost-model estimate, credence `70%`). | **R-N2:** If `PV-1` eliminates `< 40%` of bounds checks on generated decoders, emit fixed-offset table descriptors or extend `FlowState::add_const` window tracking in `prototype/src/mir_opt.rs`. |
| **`P-N3`** | Rapid Reset storm (`10,000` `HEADERS+RST_STREAM` pairs/s) on 1 connection + `50` healthy RPC streams on sibling connections | Healthy sibling connection p99 latency degrades `<= 20%`; active stream riverflows on attacker connection `<= 128`; `GOAWAY(ENHANCE_YOUR_CALM)` emitted `< 25 ms`. | Same-read batch coalescing drops `> 90%` of reset pairs before `spawn` (judgement, credence `75%`). | **R-N3:** If `spawn` churn before `GOAWAY` still degrades sibling p99 `> 20%`, add a 1-tick deferred-spawn ring (`<= 16` pending `HEADERS` per read) in `_h2_conn_driver`. |
| **`P-N4`** | Elastic `std/actor_mesh` HPA `1 -> 3 -> 10 -> 3` + 2-pod `SIGKILL` (`256` slots, `TTL = 2,000 ms`) | `0` double-writes; cooperative handoff unavailability `p99 <= 50 ms`; hard-kill unavailability `p99 <= 2,500 ms`; DNS watch steady-state allocs bounded to `<= 4 / poll`. | HRW rank-ordered takeover + `< 30 ms` `CMSNAP01` replay completes hard-kill failover in `~2,100–2,250 ms` (arithmetic + `P-A4`, credence `80%`). | **R-N4:** If hard-kill failover p99 exceeds `2,500 ms` under 10-pod load, lower mesh lease `TTL` to `1,500 ms` (`renew = 375 ms`) or add mTLS connection-EOF voter hint (`O5`). |

---

## 7. Open Owner Decisions (`O1..O6`)

Each open point presents concrete options with measurable trade-offs, **one clear recommendation**, and a **reversal trigger** ([START_HERE.md](../../START_HERE.md) §4):

| ID | Question | Options & Trade-Offs | Recommendation | Reversal Trigger |
|---|---|---|---|---|
| **`O1`** | **Outbound wire encoding of `[(caiman.classified) = true]` fields in `caiman proto`:** Should serializing a DTO with `Classified[T]` fields onto an RPC wire require an explicit `Channel[RevealEntry]` audit witness, or allow silent serialization inside `std/grpc_net`? | **(A) Explicit `*_encode_audited(..., audit: Channel[RevealEntry])` witness:** Every outbound RPC carrying PII records an auditable `RevealEntry` (`principal`, `kind`, `reason`) and fails closed if the audit channel is full; `+1` field on `TicketClient` constructor.<br>**(B) Silent unwrap via restricted intrinsic:** Zero client audit parameter, but a buggy service can exfiltrate `Classified[Str]` to any external gRPC peer with zero audit trail (weakens `G5` / [STD_CLASSIFIED.md](../spec/STD_CLASSIFIED.md)). | **Recommend (A):** Require `Channel[RevealEntry]` stored once on the typed client struct (`TicketClient`), recording one lightweight `RevealEntry` (`32 B`, `0` heap alloc) per PII-bearing outbound RPC and failing closed on audit refusal. | Switch intra-cluster mTLS mesh calls to a startup-attested context capability (`AuditBatchPermit`) if per-RPC `RevealEntry` channel sends exceed `3%` of unary RPC CPU instructions in `P-N1`. |
| **`O2`** | **Cleartext HTTP/2 (`h2c`, prior knowledge) policy in `std/h2_server` and `GrpcChannelPool`:** How strictly should `h2c` be gated? | **(A) Disabled by default; requires explicit `H2TransportMode::CleartextTrustedMesh` variant** (reported as a `net_cleartext_h2c` row in `caiman --audit`).<br>**(B) Forbid `h2c` entirely (TLS 1.3 only):** Maximum transport security, but prevents zero-TLS loopback benchmarks and Linkerd/Envoy local-pod mesh deployments where a local CNI/ztunnel terminates mTLS.<br>**(C) Auto-detect `h2c` on any listener:** Risk of accidental plaintext deployment. | **Recommend (A):** Default all constructors to `Tls13AlpnH2` / `Mtls13AlpnH2`; allow `CleartextTrustedMesh` only by explicit enum selection and surface every site in `caiman --audit`. | Restrict `CleartextTrustedMesh` to `127.0.0.1` / `[::1]` loopback addresses at bind time if any staging security audit flags an accidental `0.0.0.0` `h2c` listener. |
| **`O3`** | **gRPC payload compression (`grpc-encoding: gzip`) in v1.0:** Should `std/grpc_net` ship `identity` (uncompressed) only in v1.0, or link `zlib` / pure-Caiman DEFLATE? | **(A) `identity` only in v1.0** (`compressed == 1` returns `GrpcStatus::Unimplemented` `12` + `grpc-accept-encoding: identity`, matching [PURE_CAIMAN_H2_GRPC_PROTOBUF_SPEC.md](PURE_CAIMAN_H2_GRPC_PROTOBUF_SPEC.md) §0.2): Zero FFI attack surface, zero decompression-bomb (`zip-bomb`) memory vector.<br>**(B) Link system `libz` via FFI:** Interoperates with clients forcing `gzip`, but adds C FFI in the wire parser path.<br>**(C) Pure-Caiman DEFLATE (`std/compress`):** Preserves `0` `@foreign`, costs 1–2 extra lanes. | **Recommend (A):** Ship `identity` only for v1.0; advertise `grpc-accept-encoding: identity` so compliant gRPC peers (`grpc-go`, `tonic`, Envoy) automatically send uncompressed frames. | Schedule pure-Caiman bounded `std/flate` (`v1.1`) if an external third-party gRPC integration mandates `gzip` and refuses `grpc-accept-encoding: identity` negotiation. |
| **`O4`** | **gRPC Server Reflection (`grpc.reflection.v1.ServerReflection`) default & access control:** Should build-time descriptor reflection be compiled in by default? | **(A) Off by default (`--emit-descriptors` opt-in + `enable_reflection: false` default; restricted to mTLS admin role when enabled in prod):** Zero binary size bloat (`0 B` descriptors unless asked) and prevents schema enumeration on public gateways.<br>**(B) Always on:** Convenient for `grpcurl`, adds `10–80 KiB` static `Bytes` per schema and exposes service inventory to unauthenticated peers. | **Recommend (A):** Keep reflection opt-in at both codegen (`--emit-descriptors`) and server config (`enable_reflection: false`), requiring `AuthProof` admin role when enabled on non-loopback listeners. | Enable `--emit-descriptors` by default in debug builds (`caiman dev`) if developer ergonomics feedback shows frequent friction with `grpcurl` during local prototyping. |
| **`O5`** | **Poison-message DLQ backpressure policy in `std/actor_mesh/supervisor.cm`:** What happens if an actor hits `3` crashes on a poison message and `dlq_sink` (`broker/s1` or Postgres DLQ) is unreachable/full? | **(A) Fail-closed slot pause with backoff retry:** Supervisor holds the poison envelope, pauses `Ask` intake on that slot (`MeshError::Overloaded` -> HTTP `503`), and retries `dlq_sink` with jittered backoff so zero failed commands are ever silently lost.<br>**(B) Drop oldest DLQ record in memory (`DropOldest`):** Keeps slot live during DLQ outage, but loses forensic evidence of failed transactional commands (violates [FAILURE_MODEL.md](FAILURE_MODEL.md) rule 5). | **Recommend (A):** Fail closed by default (`DlqOverflowPolicy::PauseSlot`), with an explicit audited `DlqOverflowPolicy::SpillLocalDisk(dir_path)` option writing CRC-framed `CAMFDLQ1` files via `file_append` when disk is available. | Enable `SpillLocalDisk` as default on pods with an attached writable volume if a transient `broker/s1` DLQ partition stalls healthy commands on an actor slot in staging chaos runs. |
| **`O6`** | **Kubernetes peer discovery mechanism (`std/dns` Headless Service `SRV` vs. Kubernetes Watch API over `std/httpsclient`):** How should `std/actor_mesh` discover HPA peer pods in v1.0? | **(A) Headless Service DNS (`SRV` + `A`/`AAAA` polling via `std/dns` every `1 s`):** Zero Kubernetes RBAC `ServiceAccount` ClusterRole permissions needed, zero JSON Watch stream coupling to K8s API server versions, works identically on K8s, Docker Compose, ECS Service Connect, and Nomad.<br>**(B) Direct K8s `EndpointSlice` HTTPS Watch API:** Push notification in `~100 ms` instead of `~500–1,000 ms` DNS poll, but requires K8s RBAC tokens, K8s JSON schema maintenance, and breaks non-K8s deployments. | **Recommend (A):** Use Headless Service DNS via `std/dns` as the single portable v1.0 discovery mechanism (scale-up is proactive via HRW handoff; scale-down is instant `< 50 ms` via `SIGTERM` `CAMF` gossip, so DNS latency never sits on the failover critical path!). | Add an optional `std/k8s_endpoints` `Watch[MeshTopology]` provider behind the same `Watch` channel only if clusters `> 100` actor pods hit CoreDNS query-rate limits at `1 Hz`. |

---

## 8. Implementation Backlog Breakdown (Volley Relay Ready)

All `12` items below are sized `S` or `M`, carry `<= 5` testable blocking acceptance criteria, touch disjoint file scopes for parallel wave execution, and preserve `tools/complexity_ratchet.py` (`+0` across all 6 counters):

| Item ID | Size | Title | Exact File Scope | `depends` | Blocking Acceptance Criteria (`<= 5`, Testable) |
|---|---|---|---|---|---|
| **`N-01`** | `M` | `std/h2_server` core: per-connection TLS 1.3 / `h2c` driver, permits, & vectored/coalesced writes | `std/h2_server/caiman.toml`, `std/h2_server/config.cm`, `std/h2_server/conn_driver.cm`, `std/h2_server/server.cm`, `prototype/tests/h2_server_pkg.rs` | `B-2398`, `B-2405`, `B-2410`, `B-2426` | 1. `0` `@foreign` rows in `std/h2_server/` under `caiman --audit`; passes `--lint-deny` with `0` `allow:` overrides.<br>2. Enforces TLS 1.3 (`772`), ALPN `"h2"`, and mTLS SPIFFE URI prefix; refuses `h2c` unless `CleartextTrustedMesh` is selected.<br>3. Passes applicable RFC 9113 `h2spec` sections (`3..8`, `hpack`).<br>4. Connection and global stream permit semaphores bound active riverflows; `tls_sessions_live() == 0` and `live_allocs == 0` after close under ASan/LSan. |
| **`N-02`** | `M` | `std/h2_server` flow control, Rapid Reset (`CVE-2023-44487`) token bucket, & `D1` `PING`/`GOAWAY` drain | `std/h2_server/stream_io.cm`, `std/h2_server/conn_driver.cm`, `prototype/tests/h2_rapid_reset_sim.rs`, `docs/spec/STD_H2_SERVER.md (new)` | `N-01`, `D1` | 1. `WINDOW_UPDATE` emitted strictly on `H2StreamRx` channel drain (`unread_bytes <= initial_stream_window`).<br>2. Same-read `HEADERS+RST_STREAM` coalescer + `H2ResetBucket` emits `GOAWAY(ENHANCE_YOUR_CALM)` on `10,000`-reset storm while 50 sibling RPCs succeed (`P-N3`).<br>3. Two-phase `GOAWAY(2^31-1)+PING` -> `GOAWAY(last_sid)` drains `100%` of in-flight streams on `SIGTERM` (`D1` `DrainWatch`).<br>4. 200-seed `--seed` Suite S1 produces identical `trace-hash:` across `--engine both`. |
| **`N-03`** | `M` | `std/grpc_net` server: 4 RPC shapes, `D1` `Context` wire propagation, & `RST_STREAM` cancel unwind | `std/grpc_net/caiman.toml`, `std/grpc_net/status.cm`, `std/grpc_net/context_wire.cm`, `std/grpc_net/streaming.cm`, `prototype/tests/grpc_net_streaming.rs` | `N-02`, `B-2388`, `D1` | 1. Unary, Server-Streaming, Client-Streaming, and Bidi-Streaming pass over TLS 1.3 + mTLS with 5-byte framing across arbitrary H2 `DATA` splits.<br>2. Each decoded message executes in a per-message lexical `arena` (`O(1)` steady-state memory over `100,000`-message stream).<br>3. `ctx.remaining_ns()` <-> `grpc-timeout` and W3C `traceparent` propagate end-to-end; internal `"CAPM"` v1 trailers stripped on non-mTLS peers.<br>4. Mid-stream `RST_STREAM` or deadline expiry cancels the stream riverflow and unwinds linear permits/arenas (`live_allocs == 0`). |
| **`N-04`** | `S` | `std/grpc_net` `D3` 5-phase middleware, `GrpcSafeStatus`, `grpc.health.v1`, & static reflection | `std/grpc_net/middleware.cm`, `std/grpc_net/health_reflect.cm`, `prototype/tests/grpc_net_middleware.rs` | `N-03`, `B-2466`, `B-2476`, `D3` | 1. `GrpcSafeStatus` is `opaque` (`E0706` compile-fail outside `std/grpc_net`); zero raw internal error strings or `Classified[T]` reach `grpc-message`.<br>2. Fixed 5-phase `Observe -> Protect -> Authn/Authz -> Validate -> Sanitize` pipeline maps GCRA/bulkhead shed to status `8` (`0` steady-state allocs).<br>3. `grpc.health.v1.Health` (`Check` & `Watch`) flips to `NOT_SERVING` on `D1` `DrainState` entry.<br>4. `ServerReflection` defaults to `false` and serves static build-time `Bytes` (`0` runtime reflection). |
| **`N-05`** | `M` | `std/grpc_net` `GrpcChannelPool`: `@wire` `app`-lifetime multiplexed client + `std/resilience` hooks | `std/grpc_net/client_pool.cm`, `prototype/tests/grpc_channel_pool.rs`, `docs/spec/STD_GRPC_NET.md (new)` | `N-03`, `B-2409`, `B-2474`, `B-2477`, `D2` | 1. Multiplexes `>= 64` concurrent streams across `N = 4` warm TLS 1.3 connections using `P2C` selection.<br>2. Transparently drains `GOAWAY` connections (`<= last_sid`), reconnects with `50..2,000 ms` jittered backoff, and enforces `30 s` keepalive `PING`.<br>3. Integrates `CircuitBreaker`, `Bulkhead`, and `grpc_pool_call_unary_hedged` requiring `IdempotentReadWitness` (`E0706`/`E0408` compile-fail on non-idempotent RPC).<br>4. `grpc_pool_close` drains all worker riverflows cleanly (`tls_sessions_live() == 0`). |
| **`N-06`** | `M` | `caiman proto` parser & semantic IR in Rust (`proto3` + `caiman/options.proto`, `0` `protoc`) | `prototype/src/proto_gen.rs`, `prototype/src/main.rs`, `prototype/tests/proto_parser.rs` | none | 1. Parses `syntax = "proto3"`, `package`, `import` (cycle check), `message` (nested), `enum`, `oneof`, `optional`, `repeated`, `map<K,V>`, `service`, `rpc` (`stream`), and `[(caiman.classified) = true]` / `(caiman.idempotent)` with `0` external `protoc`.<br>2. Rejects `proto2`, `required`, `group`, `extensions`, reserved collisions, tags `19000..19999`, and classified `map` keys with exact `file:line:col` `P0001..P0012` diagnostics.<br>3. Recursive message SCC detector identifies cyclic fields requiring arena box indirection. |
| **`N-07`** | `M` | `caiman proto generate` DTO & `PV-1` codec emitter (`Classified[T]` + `--check` gate) | `prototype/src/proto_gen.rs`, `std/grpc_ipc/protobuf.cm`, `prototype/tests/proto_codegen_diff.rs` | `N-06`, `B-2288`, `B-2388` | 1. Emits byte-identical `.cm` across Tier-1 hosts (`--check` drift gate), sharded `< 380` lines/file, `<= 45` lines/fn, `0` `@foreign`, `0` `allow:` overrides.<br>2. `[(caiman.classified) = true]` emits `Classified[Str\|Bytes\|Int]`, `classified_fields` in `caiman.toml`, and `*_encode_audited` failing closed on full `Channel[RevealEntry]` (`E0406` compile-fail on accidental `print`).<br>3. Coalesced `pos + 16 <= end` window guards eliminate `>= 60%` of inner `Check(Bounds)` under `PV-1` (`P-N2`).<br>4. Passes embedded `protoc` golden vector corpus + `10,000`-seed wire mutation fuzzer (`Suite S3`, `--engine both`). |
| **`N-08`** | `M` | `caiman proto generate` gRPC server `trait` ports, typed clients, & `--seed` zero-socket loopback | `prototype/src/proto_gen.rs`, `std/grpc_net/loopback.cm`, `prototype/tests/proto_grpc_loopback.rs` | `N-04`, `N-05`, `N-07`, `D2` | 1. Emits `@wire`-ready server `trait <Service>[E: Error]`, router binder, typed `<Service>Client`, and `IdempotentReadWitness` helpers for `(caiman.idempotent) = true` RPCs.<br>2. `<service>_client_loopback` runs all 4 RPC shapes + `D3` middleware in memory on `--engine both` with `0` sockets.<br>3. 200-seed `Suite S2` fault-injection test verifies identical `trace-hash:` across interpreter and sanitized C. |
| **`N-09`** | `M` | `std/actor_mesh` supervision trees (`OneForOne`, `RestForOne`, backoff, & `CAIMAUD1` poison DLQ) | `std/actor_mesh/supervisor.cm`, `std/actor_mesh/caiman.toml`, `prototype/tests/actor_supervisor_pkg.rs` | `B-2408`, `B-2467` | 1. `0` `@foreign` calls; runs identically on `--engine both` with `0` steady-state allocations on healthy message dispatch.<br>2. `OneForOne` restarts only faulted child; `RestForOne` stops suffix LIFO and restarts prefix-to-suffix FIFO from `CMSNAP01` + tail.<br>3. Overflow-safe integer-`ppm` jittered backoff and sliding `max_restarts / window_ms` ring escalate and release slot leases on intensity breach.<br>4. 3rd fault on identical envelope fingerprint seals a verified SHA-256 `CAIMAUD1` entry, quarantines `DlqQuarantineRecord` (fail-closed on full `dlq_sink`), and replies `PoisonQuarantined`. |
| **`N-10`** | `S` | `std/actor_mesh` Kubernetes Headless Service DNS watcher (`SRV`/`A`/`AAAA` -> `Watch[MeshTopology]`) | `std/actor_mesh/discovery.cm`, `prototype/tests/actor_dns_discovery.rs` | `B-2409`, `B-2420`, `D1` | 1. Polls `_port._tcp.<svc>` `SRV` + `A`/`AAAA` (with `A`/`AAAA` fallback) via `std/dns` using `CAIMAN_DNS_SERVERS` loopback DNS in hermetic tests.<br>2. Authenticates new peers over mTLS 1.3 + SPIFFE `GEN_URI` SAN (`std/acl`) and applies `stabilization_ms` dampening before publishing `MeshTopology`.<br>3. Bounded memory (`<= 4` allocs/poll, `live_allocs == 0` on `D1` `DrainWatch` shutdown). |
| **`N-11`** | `M` | `std/actor_mesh` elastic HRW slot rebalancing (`1 -> 3 -> 10 -> 3`, `<= 2.5 s` failover, `0` split-brain) | `std/actor_mesh/rebalance.cm`, `std/actor_mesh/failover.cm`, `prototype/tests/actor_elastic_hpa_sim.rs`, `docs/spec/STD_ACTOR_MESH.md` | `N-09`, `N-10`, `B-2431` | 1. `mesh_hrw_owner` moves only the minimal `~256 / (k + 1)` slots on `k -> k + 1` scale-up (`0` churn among existing peers).<br>2. Cooperative `CMSNAP01` + `lease_release` + `CAMF_KIND_HANDOFF_PREP` wave handoff (`<= 8` slots / `100 ms`) achieves `p99 <= 50 ms` unavailability on scale-up and `SIGTERM` scale-down.<br>3. Hard-kill during `10 -> 3` achieves `p99 <= 2,500 ms` takeover (`P-N4`) via rank-ordered HRW delays (`0 / 40 / 80 ms`) + `FenceBarrier`.<br>4. 200-seed `Suite S4` (`1 -> 3 -> 10 -> 3` + `2-vs-1` CAP split + poison messages) proves `0` split-brain double-writes on `--engine both` and ASan/LSan. |
| **`N-12`** | `M` | Native `x86_64-linux-gnu` (`P4`) paired gRPC & mesh benchmarks vs. Rust `tonic` and Go `grpc-go` | `bench/primitives/predictions.json`, `bench/grpc_compare/`, `docs/measurements/RESULTS_GRPC_V1.md (new)` | `N-05`, `N-08`, `N-11` | 1. Pre-registers `P-N1..P-N4` in `bench/primitives/predictions.json` before any benchmark execution (`DECISIONS 87.2`).<br>2. Runs paired unary (`64 B`, `4 KiB`), server-streaming (`100 x 1 KiB`), and 64-stream TLS 1.3 workloads against Rust `tonic` and Go `grpc-go` on native `x86_64-linux-gnu`.<br>3. Records full provenance (`DECISIONS 73.1`), CPU profile (`--profile`), resource counters (`DECISIONS 103.54`), and paired bootstrap intervals adhering strictly to `DECISIONS 62.3` claims discipline. |
