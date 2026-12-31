# Standard library: gRPC over HTTP/2 and TLS 1.3 (`std/grpc_net`)

Status: current
Area: std
Covers: std/grpc_net/, prototype/src/proto_gen.rs

`std/grpc_net` sends and receives gRPC messages over encrypted HTTP/2 connections with pooling, safety trailers, health checks, and an in-memory loopback transport.

```caiman
import std.grpc_net.client_pool;
let pool = grpc_pool_connect(grpc_pool_cfg_default("127.0.0.1", port, H2TransportMode::CleartextTrustedMesh, 0), dns, cb, bh)?;
let resp = grpc_pool_call_unary(pool, ctx, "/echo.Echo/Say", payload)?;
```

## 1. Architecture and safety model

`std/grpc_net` composes `std/h2_server`, `std/grpc_ipc`, `std/ctx`, `std/resilience`, `std/tls`, `std/dns`, `std/auth`, `std/authz`, `std/apm`, `std/obs`, `std/syncx`, and `std/acl` across seven focused modules.

1. **`status.cm`**: Defines opaque `GrpcSafeStatus`, `GrpcNetError` (`impl Error` + `Convert` from `CtxErr`, `ResilienceErr`, `H2ServerErr`, and `ProtoError`), and static numeric gRPC catalog messages so raw internal errors or classified fields never leak onto the wire.
2. **`context_wire.cm`**: Maps `Context` deadlines (`grpc-timeout`), W3C `traceparent` spans, peer SPIFFE URIs, and `CAPM v1` mTLS telemetry trailers (`grpc_ctx_filter_apm_trailer` strips `CAPM v1` unless `is_mtls` is true).
3. **`streaming.cm`**: Runs unary, server-streaming, client-streaming, and bidirectional gRPC streams over `std/h2_server` inside per-message bounded `arena` scopes (`GrpcServer`, `GrpcServerSendStream`, `GrpcServerRecvStream`, `GrpcClientRecvStream`, `GrpcBidiStream`, `GrpcByteHandler`).
4. **`middleware.cm`**: Implements the 5-phase interceptor pipeline (`PreArenaShed` with zero-allocation GCRA + `Bulkhead` -> `TransportMeta` -> `AuthVerify` -> `ErrorBoundary` -> `ApmTrailer`), plus actor-hosted `GrpcMiddlewareHandle` and `GrpcShedPermit` (`resource type`).
5. **`health_reflect.cm`**: Serves `grpc.health.v1.Health` (`Check` / `Watch`, switching automatically to `NotServing` on `DrainState`) and mTLS-gated static `ServerReflection` (`enabled = false` by default).
6. **`client_pool.cm`**: Multiplexes concurrent HTTP/2 streams across warm TLS 1.3 or h2c connections (`N = 4` default, `100` streams/conn) with Power-of-Two-Choices (`P2C`) selection, transparent `GOAWAY` drain, jittered `50..2,000 ms` reconnect backoff, `30 s` keepalive `PING`, `CircuitBreaker`, `Bulkhead`, and witness-gated hedged unary reads (`grpc_pool_call_unary_hedged` requiring `IdempotentReadWitness`).
7. **`loopback.cm`**: Provides a zero-socket deterministic `GrpcLoopbackTransport` (`vb_`-encoded request/response slabs and 5-phase middleware) for unit verification and deterministic fault injection (`chunk_split`, `drop_rate_ppm`, `inject_rst_at_msg`, `rtt_ms`, `deadline_ms`, `is_mtls`).

## 2. `GrpcChannelPool` API (`std/grpc_net/client_pool.cm`)

| Symbol | Signature / Role |
|---|---|
| `grpc_pool_cfg_default` | `(host, port, mode, tls_ctx): GrpcPoolConfig` (`conns_per_endpoint = 4`, `keepalive_ping_ms = 30000`) |
| `grpc_pool_connect` | `(cfg, dns_cache, own breaker, own bulkhead): Result[GrpcNetError, GrpcChannelPool]` |
| `grpc_pool_active_conns` | `(pool: borrow GrpcChannelPool): Int` |
| `grpc_pool_call_unary` | `(pool, ctx, method_path, req_proto): Result[GrpcNetError, Bytes]` |
| `grpc_pool_call_unary_hedged` | `(pool, ctx, witness: borrow IdempotentReadWitness, stagger_ms, method_path, req_proto): Result[GrpcNetError, Bytes]` |
| `grpc_pool_open_server_stream` | `(pool, ctx, method_path, req_proto): Result[GrpcNetError, GrpcClientRecvStream]` |
| `grpc_pool_open_bidi_stream` | `(pool, ctx, method_path): Result[GrpcNetError, GrpcBidiStream]` |
| `grpc_pool_close` | `(own pool: GrpcChannelPool): Result[GrpcNetError, Unit]` (`tls_sessions_live() == 0`, `live == 0`) |

## 3. Loopback & `caiman proto` service codegen (`prototype/src/proto_gen.rs`)

- Packages without `service` declarations remain on `layer = 4` with `depends = ["std", "grpc_ipc"]`.
- Packages defining `service` blocks upgrade `caiman.toml` to `layer = 6` (`depends = ["std", "ctx", "resilience", "grpc_ipc", "grpc_net"]`) and emit `<stem>_grpc.cm` (sharded under 350 lines/file) containing `trait <Service>`, `<svc>_method_routes`, `<svc>_dispatch_*`, `<Service>Client`, `idempotent` witness + `<svc>_<rpc>_hedged` helpers for RPCs marked with `(caiman.idempotent) = true` or `(caiman.method).idempotent = true`, `<svc>_loopback_<rpc>`, and `<svc>_client_loopback`.
