# std/sse: RFC/WHATWG EventSource Codec & Bounded Fan-Out Hub

Status: current
Area: spec
Covers: std/sse/caiman.toml, std/sse/codec.cm, std/sse/hub.cm

`std/sse/` is a layer-2 pure-Caiman package (`package = "sse"`, `depends = ["std"]`, `shared = ["std"]`, `opaque = ["SseHub"]`) implementing the WHATWG EventSource wire codec (`codec.cm`) and a bounded flat-ring fan-out hub with HTTP/1.1 chunked streaming (`hub.cm`).

## 1. Error Enum & Wire Codec (`codec.cm`)

```caiman
enum SseError { InvalidField, TooLarge, Lagging, Closed, Io, Timeout }
impl Error for SseError { code: "sse", retryable: false, personal: false }
```

`codec.cm` is pure Caiman and runs identically on both engines (`--engine both`):

- `sse_event_encoded_len(id, event, data)` computes the exact encoded byte length with zero allocations. Rejects `\r`, `\n`, or `\0` in `event` with `Err(SseError::InvalidField)`, and rejects payloads exceeding `SSE_MAX_FRAME_BYTES` (`16,777,216` bytes) with `Err(SseError::TooLarge)`.
- `sse_event_encode(out, id, event, data)` appends:
  - `id:<id>\n` when `id >= 0`,
  - `event:<event>\n` when `bytes_len(event) > 0`,
  - `data:<line>\n` per line of `data` (splitting on `\r\n`, `\n`, and bare `\r`; empty `data` emits `data:\n`),
  - trailing `\n`.
  Omitting the optional post-colon space matches WHATWG EventSource §9.2.6 so a 22-char `base64url` delta with `id < 0` and empty `event` encodes to exactly **29 bytes** (`data:<22>\n\n`).
- `sse_chunk_encode(id, event, data)` computes `<hex>\r\n<event>\r\n` and allocates **exactly 1 `Bytes`** (`runtime_stat(0)` delta `== 1`, `runtime_stat(3)` delta `== 1`).
- `sse_retry_encode(out, retry_ms)` writes `retry:<ms>\n\n` (rejects `retry_ms < 0` with `Err(SseError::InvalidField)`).
- `sse_comment(out, text)` writes `:<text>\n\n` (or `:\n\n` when empty; rejects `\r`, `\n`, `\0` with `Err(SseError::InvalidField)`).

## 2. Flat-Ring Hub & Slow-Consumer Discipline (`hub.cm`)

`SseHub` (`opaque`) holds `sub_reg: Channel[Channel[Bytes]]`, `bcast_ch: Channel[Bytes]`, `resync_ch: Channel[Bytes]`, `ctrl_ch: Channel[Int]`, `done_ch: Channel[Int]`, and `max_subs: Int`. The hub riverflow (`_sse_hub_loop`) blocks on `ctrl_ch` (no busy-wait `yield()` loop) and rotates a flat `Channel[Channel[Bytes]]` subscriber ring + parallel `Channel[Int]` slot ring + flat `Bytes` metadata buffer (`32` bytes per subscriber slot: `sub_id`, `resyncs`, `win_start_ms`, `alive`).

- **Pre-allocated ring**: subscriber registration and fan-out perform `0` ring or metadata allocations during broadcast (`O(1)` 3-frame `Suspend` overhead per broadcast).
- **`unique Bytes` vs `N`-way fan-out**: `sse_chunk_encode` allocates `1` `Bytes` (`runtime_stat(3)` delta `== 1`) and `N = 1` subscriber fan-out moves that single `Bytes` with `0` payload copies (`bytes_new` delta `== 1`). Because Caiman's `Bytes` type is `unique` (single-owner, `E0102` on reuse after move, no RC header in `runtime/rt_bytes.h`), fan-out over `Channel[Bytes]` to `N >= 2` subscribers must copy `frame` for the first `N - 1` subscribers (`bytes_new` delta `== N`).
- **Slow-consumer discipline**: each subscriber uses a bounded 16-slot `Channel[Bytes]` (`channel(16, Fail)`). When `send` returns `Err(Full)`:
  1. Drain the subscriber's 16-slot channel.
  2. Read `monotonic_ms()`: if `> 30,000 ms` since window start, reset window and set `resyncs = 1`; else increment `resyncs`.
  3. If `resyncs >= 3`, mark slot dead (`alive = 0`), enqueue `event:close\ndata:lagging\n\n` plus the empty `Bytes` close sentinel, and drop the channel from the ring.
  4. Otherwise enqueue 1 `event:resync` frame with the latest snapshot (`sse_hub_set_resync`).

## 3. HTTP/1.1 Writer & `P-A3` Idle State

- `sse_write_head(c, write_ms)` writes `HTTP/1.1 200 OK`, `Content-Type: text/event-stream`, `Cache-Control: no-store`, `Transfer-Encoding: chunked`, `\r\n` under `net_deadline(write_ms)`.
- `sse_serve_sub(c, rx, write_ms)` streams chunked frames from `rx` to `c` under `net_deadline(write_ms)` (returning `Err(SseError::Timeout)` on a non-reading peer) and writes `0\r\n\r\n` on the empty close sentinel.
- `sse_handshake_read(c, read_ms)` and `sse_extract_idle_state(http_st)` extract `Last-Event-ID` into a `16`-byte (`<= 64 B`) idle state buffer and drop the `http_new` parser window (`>= 2,561 B`) before entering the idle SSE stream (`P-A3`).
