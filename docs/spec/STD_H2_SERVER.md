# std/h2_server: TLS 1.3 / mTLS HTTP/2 Server, Flow-Control Backpressure, Rapid Reset Defense & Graceful Drain

Status: current
Area: spec
Covers: std/h2_server/caiman.toml, std/h2_server/h2_server.cm, std/h2_server/stream_io.cm, std/h2_server/conn_driver.cm

One-line child sentence: `std/h2_server` accepts multiplexed HTTP/2 streams over verified TLS 1.3 or trusted-mesh TCP connections, throttles fast senders with channel-coupled flow control, sheds Rapid Reset storms, and drains in-flight requests cleanly on shutdown.

`std/h2_server` is a layer-3 package (`package = "h2_server"`, `depends = ["std", "h2", "tls"]`, `shared = ["std", "h2", "tls"]`, `opaque = ["H2Server", "H2ResetBucket", "H2StreamTx", "H2StreamRx"]`, `0` `@foreign` declarations). Pure-Caiman connection driver and stream framing logic run identically on both engines (`--engine both`), while live TLS 1.3 / mTLS connections delegate cryptography to `std/tls` memory BIOs (`--run-c`).

## 1. Transport Modes & Stage-F2 Linearity (`B-2516`)

- **`H2TransportMode::TlsAlpnH2`**: Requires TLS 1.3 (`tls_version(sess) == 772`) and negotiated ALPN `"h2"` (`tls_alpn_into`); non-`"h2"` ALPN or lower TLS versions fail closed (`AlpnNotH2` / `TlsHandshakeFailed`).
- **`H2TransportMode::MtlsSpiffe`**: Enforces TLS 1.3 + ALPN `"h2"` plus verified client certificate `GEN_URI` SAN authorization (`tls_peer_uri_san_into` checked via `std/acl` `SubjectTab` and `acl_authorize_bit_tab` / `acl_check_tab`); unauthorized peers fail closed (`UnauthorizedPeer`).
- **`H2TransportMode::CleartextTrustedMesh`**: Opt-in prior-knowledge `h2c` mode (`tls_ctx = 0`) intended only for trusted mesh hops and explicitly surfaced by `caiman-proto --audit`.
- **Linear F2 Handle Safety (`E1505`)**: `H2Server` stores `tls_ctx: Int` (`0` in `CleartextTrustedMesh`). Each accepted `(conn: Conn, tls: Option[TlsSession])` pair stays strictly stack-local inside `_h2_conn_driver` and is closed via `tls_shutdown_send` + `s.close()` + `conn.close()` on exit (`tls_sessions_live() == 0`).

## 2. Bounded Concurrency, Flow Control & Write Coalescing (`B-2516`, `B-2517`)

- **Three Permit Tiers**: `max_conns` (`4,096`), `max_global_streams` (`16,384`), and per-connection `max_concurrent_streams` (`128` default, advertised in initial `SETTINGS`).
- **`1 MiB` Connection Window Upgrade**: Immediately after client connection preface verification, the server emits initial `SETTINGS` and a stream-`0` `WINDOW_UPDATE` upgrading `conn_recv_win` to `1,048,576` B while preserving `init_stream_window = 65,535` B per stream.
- **Channel-Coupled `WINDOW_UPDATE` (`O3`)**: Incoming `DATA` frames decrement `std/h2/fsm.cm` receive windows with zero automatic `WINDOW_UPDATE` on socket read. Credit is replenished via `h2_stream_rx_recv_and_credit` / `h2_stream_rx_try_recv` only when `unacked_credit >= init_stream_window / 2`.
- **Write Coalescing**: `CleartextTrustedMesh` batches frames via `vb_` into `io_tcp_write_parts` (`h2_flush_cleartext_parts`); TLS/mTLS modes coalesce pending frames into contiguous single-record `<= 16,384` B `tls_send` writes (`h2_flush_tls_record`).
- **SSE Delegation**: Requests carrying `accept: text/event-stream` (`h2_headers_want_sse`) delegate streaming via `h2_sse_delegate_request` to `std/h2/h2_sse.cm::H2SseMux`.

## 3. Rapid Reset (`P-N3`), Stall Eviction & 2-Phase `GOAWAY + PING` Drain (`B-2517`)

- **Same-Read `HEADERS + RST_STREAM` Coalescing**: `h2_conn_step_wire_chunk` pre-scans complete `RST_STREAM` frames in the read buffer before admitting streams; same-read pairs cancel at `0` worker spawns while keeping HPACK state synchronized.
- **40-Byte `H2ResetBucket`**: Fixed 5-`Int` (`40 B`) integer milli-token bucket (`0` heap allocations) charging `1,000` for same-read coalesced resets, `1,000` for early client resets (`<= 50 ms`), `250` for late client resets (`> 50 ms`), and `0` for server-initiated resets. Exhaustion increments `caiman_h2_rapid_reset_goaway_total`, emits `GOAWAY(last_peer_sid, ENHANCE_YOUR_CALM = 11)`, and returns `Err(H2ServerErr::RapidResetCalmed)`.
- **Stalled Outbound Stream Eviction**: Streams whose `send_window == 0` stalls past `stream_write_stall_ms` (`15,000 ms`) are evicted with `RST_STREAM(H2_ERR_FLOW_CONTROL_ERROR = 3)` (`h2_conn_evict_stalled`).
- **2-Phase `GOAWAY + PING` Drain**: Triggering `drain_ch` (`h2_server_trigger_drain`) closes the listener and fans out `stop_ch: Channel[Int]` signals across active connection drivers (`stop_fanout_ch`). Each driver emits `GOAWAY(2147483647, NO_ERROR)` + `PING`, advances to `GOAWAY(last_peer_sid, NO_ERROR)` on matching `PING ACK` (or `1,000 ms` fallback), drains in-flight streams up to `drain_budget_ms` (`25,000 ms`), cancels stragglers, and flushes `tls_shutdown_send`.

## 4. Public API Summary

- Configuration & stream I/O (`std/h2_server/stream_io.cm`): `h2_server_cfg_default`, `h2_server_cfg_valid`, `h2_reset_bucket_new`, `h2_reset_bucket_take`, `h2_stream_rx_new`, `h2_stream_tx_new`, `h2_stream_rx_try_recv`, `h2_stream_tx_send_headers`, `h2_stream_tx_send_data`, `h2_stream_tx_end_stream`, `h2_send_response_parts`, `h2_sse_delegate_request`, `h2_flush_cleartext_parts`, `h2_flush_tls_record`.
- Connection FSM (`std/h2_server/conn_driver.cm`): `h2_conn_driver_new`, `h2_conn_emit_initial_settings`, `h2_conn_step_wire_chunk`, `h2_conn_take_req`, `h2_stream_rx_recv_and_credit`, `h2_conn_evict_stalled`, `h2_conn_begin_drain_phase1`, `h2_conn_advance_drain_phase2`, `h2_conn_telemetry`.
- Server & verification (`std/h2_server/h2_server.cm`): `h2_server_new`, `h2_server_acl_allow_spiffe`, `h2_server_verify_tls_alpn`, `h2_server_verify_mtls_peer`, `h2_server_accept_one`, `h2_server_listen_and_serve`, `h2_server_trigger_drain`, `h2_server_close`.

## 5. Worked Example

```caiman
import std.acl;
import std.tls.tls;
import std.h2_server.stream_io;
import std.h2_server.h2_server;

pub fn main() with Foreign[Tls], Net, Suspend, Spawn, Clock {
    let cfg = h2_server_cfg_default(H2TransportMode::CleartextTrustedMesh);
    match h2_server_new(cfg, 0, acl_tab_new()) {
        Ok(srv) => {
            h2_server_trigger_drain(srv);
            h2_server_close(srv);
        },
        Err(_) => {},
    }
}
```
