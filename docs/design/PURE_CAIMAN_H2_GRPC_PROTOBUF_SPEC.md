# Pure-Caiman Wire Stack Architecture (`std/protobuf`, `caiman proto`, `std/h2`, `std/grpc`)

Status: draft
Area: std
Covers: std/data.cm, std/http.cm, std/httpnet.cm, std/tls.cm, prototype/src/mir_opt.rs

**Date:** 2026-12-24. **Supersedes:** none. **Base:** `07bacddb5`.
**Gating:** Post-`Item P3` (`B-2136` completion-shaped `runtime/os/os.h` + macOS `kqueue`) and `B-1050` (`std/tls/` ALPN/subject primitives), with `std/protobuf` also building on `PV-1` (`B-2288`, already `done`).

---

## 0. Authority, Grounding, and Scope

This specification defines the v1.0 pure-Caiman wire stack (`std/protobuf`, `caiman proto`, `std/h2`, `std/grpc`) and its TLS ALPN `h2` integration (`std/tls/`), implementing Cut 2 and Cut 3 of `docs/plans/DX_WASM_H2_GRPC_ROADMAP.md` (which narrows `B-278` and scopes `B-553`). `DECISIONS.md` wins any conflict.

### 0.1 Binding Constraints and Existing Code Grounding

| Requirement / Fact | Verified Grounding (`file:line` or `DECISIONS.md`) | Impact on Wire Stack |
|---|---|---|
| **Core identity features** | `DECISIONS.md` `103.26` | `oneof` compiles to unboxed algebraic `enum` + exhaustive `match` tag switches; no boxing, no tracing GC. |
| **Zero-FFI wire parsers** | `prototype/src/audit.rs:1-41`, `docs/spec/LANG_AUDIT.md` | `std/protobuf`, `caiman proto` output, `std/h2`, and `std/grpc` emit `0` `@foreign` declarations (`audit: foreign` = 0). Only `std/tls/` links OpenSSL via memory BIOs (`std/tls/tls.cm:1-8`, `std/tls/caiman.toml:8-11`). |
| **`PV-1` check elimination (`B-2288`)** | `prototype/src/mir_opt.rs:690-1130`, `prototype/src/mir_lower.rs:2531-2533, 2759-2768`, `docs/design/PRAGMATIC_VERIFICATION_SPEC.md` §2 | `B-2288` is `done`: `bytes_get_i8/u16/u32/u64`, constant-width `bytes_get_be`/`bytes_put_be`, and `slice` split into `Check(Bounds, n: Some(w))` + `.unchecked`, and `eliminate_checks` tracks `x + k <= len` (`FlowState::add_const`, `bounds_proved`) and `bytes_new(n)` (`FlowState::new_of`). |
| **Little-endian `bd_le` 7-byte cap** | `std/data.cm:562-575` | `bd_le(b, off, w)` rejects `w == 8` (`if w < 1 \|\| w > 7`). 64-bit `fixed64`/`sfixed64`/`double` wire accessors MUST split into two 32-bit LE halves `(lo32, hi32)` or byte-swap `bytes_get_u64` / `bytes_get_u32` rather than passing `w = 8` to `bd_le`. |
| **Varint & ZigZag primitives** | `std/data.cm:734-825` | `vr_put`, `vr_size`, `vr_len`, `vr_get`, `vr_zigzag`, `vr_unzigzag`, `vr_put_signed`, `vr_get_signed` already handle 63-bit unsigned LEB128 (`<= 9` bytes) and ZigZag (`\|n\| < 2^62`). Protobuf extends this with 10-byte wire varints (`uint64`/`int64` bit 63 sign-extension) and overlong rejection. |
| **Bounded channels & riverflows** | `std/httpnet.cm:65-77`, `prototype/src/main.rs:1353-1361` | Stackless riverflows (`spawn`) communicate via `channel(cap, Block)`. `recv` and `send` block deterministically on empty/full capacity without OS thread stacks. |
| **Deadlines & cancellation unwind** | `std/httpnet.cm:81-91`, `std/tls/tls.cm:229-263`, `docs/spec/STD_BUILTINS.md` (`R-IO-2`, `R-IO-4`), `DECISIONS 114.135`, `117.369` | `net_deadline(ms)` is bracketed (`net_deadline(ms)` before socket wait, `net_deadline(0)` immediately after) and combined with `monotonic_ms()`. Cancelled riverflows unwind linear resources and frames safely once `Item P3` (`docs/design/P3_COMPLETION_OS_BLUEPRINT.md` §4.1 `ST_WIO_CANCEL`) lands. |
| **Package & size lints** | `docs/spec/PACKAGES.md`, `docs/spec/SIZE_LINTS.md`, `std/caiman.toml` | `std/h2` and `std/grpc` live as layered nested packages (`std/h2/` layer 2 `depends = ["std"]`, `std/grpc/` layer 3 `depends = ["std", "h2", "tls"]`) once `std/` packaging limits (~60 items) apply; functions comply with `max_fn_lines <= 60`, `max_nesting <= 4`, `max_params <= 6`. |
| **Benchmark & claims discipline** | `DECISIONS.md` `62.3`, `73.1`, `103.54`, `118.64`, `118.65` | Native `x86_64-linux-gnu` (`Item P4`) paired comparison against Rust (`tonic`) and Go (`grpc-go`). Provenance names compiler commit, flags, host, image ids, build time; claims state measured intervals and host ("competitive with..."), never "faster than Rust". |

### 0.2 Explicit Non-Goals (Out of v1.0)

- **HTTP/3 / QUIC over UDP:** Remains post-v1.0 (`v1.2+` via MIT C FFI per `docs/plans/DX_WASM_H2_GRPC_ROADMAP.md` §2 & §3).
- **Hand-written TLS cryptography:** Rejected (`docs/design/TLS_BINDING_DESIGN.md` §2). TLS stays in `std/tls/` over OpenSSL memory BIOs (`std/tls/cm_tls.c`).
- **`proto2` groups (`SGROUP`/`EGROUP`), `required` fields, and extensions:** Refused at both `caiman proto` parse time and runtime wire decode.
- **gRPC compression algorithms beyond `identity` (optional `gzip` deferred post-v1):** Wire framing validates the 1-byte compression flag (`0` supported; `1` returns `UNIMPLEMENTED` unless configured).

---

## 1. `std/protobuf`: Zero-Copy Proto3 Wire Codec

### 1.1 Module Placement and Surface

`std/protobuf.cm` is a pure-Caiman Layer-1 module inside `std` (`0` `@foreign` declarations, runnable on both `interp` and `c` engines). It builds directly on `std.data` (`vr_*`, `bd_*`, `vi_*`) and Caiman's `Slice` / `arena` builtins (`prototype/src/mir_lower.rs:1950-1995, 2768`).

**Canonical error type (`ProtoError`) and limits (`ProtoLimits`):**
```caiman
enum ProtoError {
    Truncated,
    VarintOverflow,
    InvalidWireType,
    UnsupportedGroup,
    DepthExceeded,
    BudgetExceeded,
    LengthMismatch,
    InvalidUtf8,
    NegativeLength
}

struct ProtoLimits {
    max_depth: Int,       // default: 64
    max_message_bytes: Int, // default: 4_194_304 (4 MiB)
    max_fields: Int       // default: 4096
}
```
Totality rule (mirroring `std/http.cm:6-7`): no malformed wire input may panic the process (`E1410` out-of-bounds stop). Every wire cursor helper validates remaining length before calling `bytes_get*` or `slice`, returning `Err(ProtoError::...)`.

### 1.2 Wire Encoding & `std/data.cm` Reuse + 64-bit Split

| Proto3 Wire Type | ID | Encoding / Decoding Strategy |
|---|---|---|
| **Varint** (`int32`, `int64`, `uint32`, `uint64`, `bool`, `enum`) | `0` | Unsigned up to 63-bit reuses `std/data.cm:734-788` (`vr_put`, `vr_len`, `vr_get`). Full 64-bit `uint64`/`int64` (including negative `int64` 10-byte two's-complement sign extension) adds `pb_put_varint64(w, lo32, hi32)` / `pb_get_varint64` enforcing `<= 10` bytes and rejecting continuation past byte 10 (`VarintOverflow`). |
| **ZigZag** (`sint32`, `sint64`) | `0` | `sint32` uses 32-bit masked ZigZag (`(n << 1) ^ (n >> 31)`); `sint64` up to `|n| < 2^62` uses `vr_zigzag` / `vr_unzigzag` (`std/data.cm:790-804`), with full 64-bit `(lo32, hi32)` path for bit-63 boundary values. |
| **64-bit Fixed** (`fixed64`, `sfixed64`, `double`) | `1` | Because `bd_le(b, off, w)` (`std/data.cm:562-575`) forbids `w == 8`, 64-bit little-endian values read/write two 32-bit LE halves (`lo32 = bd_le(b, pos, 4)`, `hi32 = bd_le(b, pos + 4, 4)`) or use `bytes_get_u64` byte-swap inside a single 8-byte window guard (`if pos + 8 <= end`). |
| **Length-delimited** (`bytes`, `string`, embedded `message`, `packed repeated`) | `2` | Reads length varint `L >= 0`, verifies `pos + L <= end` and `L <= limits.max_message_bytes`, and yields a zero-copy view `slice(wire, pos, L)` (`borrow[wire] Slice`) or copies into the caller's lexical `arena` (`bytes_new_in(a, L)` + `bytes_copy`). |
| **Groups** (`SGROUP` / `EGROUP`) | `3`, `4` | Immediately rejected with `Err(ProtoError::UnsupportedGroup)` (`proto3` disallows groups). |
| **32-bit Fixed** (`fixed32`, `sfixed32`, `float`) | `5` | 4-byte little-endian (`bd_le(b, pos, 4)` / `bd_put_le(w, pos, 4, v)` or `bytes_get_u32` byte-swap inside a 4-byte window guard). |

### 1.3 Lexical `arena`, Zero-Copy `Slice` Views, and Unboxed `oneof` Enums

1. **Per-RPC lexical `arena` lifecycle (`O(1)` bulk free):**
   Each RPC decode executes inside `arena rpc_arena budget max_rpc_bytes { ... }`. Borrowed wire views use `slice(wire, off, len): borrow[wire] Slice` (`std/data.cm:262`, `prototype/src/mir_lower.rs:2768`) with **zero copies** when the input buffer outlives the handler; when owned sub-buffers or strings (`Str` validated via `str_from_bytes` per `docs/spec/STD_BUILTINS.md` `R-BYT-2`) are materialized for an RPC struct, `bytes_new_in(rpc_arena, len)` allocates from the bump arena and frees in `O(1)` when the `arena` block exits (`ArenaEnd`, `prototype/src/mir_lower.rs:1020-1022`).
2. **Unboxed `oneof` algebraic `enum` (`DECISIONS 103.26`):**
   A `.proto` `oneof payload { string text = 10; int64 num = 11; SubMsg sub = 12; }` lowers directly to a plain or arena-scoped Caiman `enum`:
   ```caiman
   enum PayloadOneof {
       Unset,
       Text(Str),
       Num(Int),
       Sub(SubMsg)
   }
   ```
   Last-field-wins semantics in proto3 overwrite the local `PayloadOneof` binding in place during the decode loop; `match msg.payload { ... }` compiles to a flat C tag switch with zero heap indirection.
3. **Packed `repeated` fields:**
   Both `wire_type == 2` (packed, default in `proto3` for numeric/enum scalars) and `wire_type == 0/1/5` (unpacked compatibility per Protobuf spec) append into pre-sized `vi_*` / `Vec[T]` buffers. The decoder performs a single pre-scan or bounded capacity append inside the RPC `arena`.
4. **Unknown-field skipping:**
   `pb_skip_field(wire, pos, end, wire_type, depth, limits): Result[ProtoError, Int]` advances `pos` across unrecognized tags according to `wire_type` (`0`: `vr_len` scan; `1`: `+8`; `2`: `len + payload`; `5`: `+4`; `3`/`4`: `UnsupportedGroup`; `>5`: `InvalidWireType`), checking `depth <= limits.max_depth` and `fields_seen <= limits.max_fields`.

### 1.4 Exploiting `PV-1` (`B-2288`, `mir_opt::eliminate_checks`)

In `prototype/src/mir_opt.rs:690-1130`, `eliminate_checks` maintains `Facts = Vec<(LocalId, i64, CmpKind, Rhs)>` (`x + k <= rhs`) and `FlowState::add_const` / `FlowState::new_of`. To maximize bounds-check removal in generated and hand-written `std/protobuf` decoders:

1. **Coalesced tag + fixed-width window guards:**
   Instead of checking `pos < end` byte-by-byte, decoders guard the widest fixed fast path up front:
   ```caiman
   if pos + 16 <= end {
       // PV-1 proves Check(Bounds, n: Some(w)) for tag + up to 12 bytes of fixed32/fixed64/slice
       // reads at pos, pos+1, pos+5, pos+9 without per-field runtime bounds checks.
   }
   ```
2. **Pre-sized `bytes_new(n)` encoder buffers:**
   When encoding fixed headers or serialized message envelopes of known length `n`, binding `let n = ...; var out = bytes_new(n);` allows `FlowState::new_of` (`prototype/src/mir_opt.rs:703, 835-842`) to prove output writes within `[0, n)`.
3. **Inline non-escaping fast path for varints (`1..=2` bytes):**
   When `pos + 2 <= end`, checking byte 0 (`< 128`) and byte 1 (`< 128`) in a single guarded block eliminates bounds checks on 99% of proto3 field tags (`1..16383`) and small lengths.

### 1.5 `protoc` Differential Fuzzing & Verification Plan

- **Canonical vector suite:** Record exact hex wire outputs from `protoc --encode` for every scalar type (`int32`, `int64`, `uint32`, `uint64`, `sint32`, `sint64`, `bool`, `fixed32`, `fixed64`, `sfixed32`, `sfixed64`, `float`, `double`, `string`, `bytes`), nested messages, `oneof` transitions (including last-one-wins), `packed repeated`, and `map<K,V>`.
- **Live differential test (`protoc` optional oracle):** When `protoc` is present in `PATH`, a test harness encodes/decodes randomized schemas through both `protoc` and `std/protobuf` + `caiman proto`, asserting byte-for-byte identity (skipping cleanly when `protoc` is absent while always running the embedded canonical corpus).
- **Seeded wire mutation fuzzer (`--seed`):** 10,000+ deterministic mutations (truncated payloads, 10/11-byte overlong varints, `length > remaining`, negative lengths, depth > 64 nesting bombs, `wire_type` 3/4/6/7) verified under `caiman-proto test --engine both` and ASan/UBSan/LSan.

---

## 2. `caiman proto`: Deterministic `.proto` -> `.cm` Codegen

### 2.1 CLI Interface & Package Output

```text
caiman proto <schema.proto>... --out <pkg_dir> [--pkg <name>] [--check]
```
- `--check` verifies that existing `.cm` files in `<pkg_dir>` match regenerated output byte-for-byte (CI drift gate).
- Emits `<pkg_dir>/caiman.toml` (`layer = 2`, `depends = ["std"]`, `shared = ["std"]`, `exposes = [...]`) and deterministic `<schema>_pb.cm` modules with `0` `@foreign` declarations.

### 2.2 Front-End `.proto` Parser & IR (`prototype/`)

- Supports `syntax = "proto3";`, `package`, `import` (acyclic DAG check), `option`, `message` (including nested messages/enums), `enum` (requiring zero-value first variant per proto3), `oneof`, `repeated`, `optional` (explicit presence via `Option[T]`), `map<K, V>` (desugared per proto3 wire spec to repeated key/value entry messages `(1: key, 2: value)`), and `service` / `rpc` metadata descriptors (unary, `stream` request, `stream` response).
- **Strict refusals:** `syntax = "proto2"`, `required`, `extensions`, `group`, reserved field number/name collisions, numbers outside `1..=536_870_911` or in `19000..=19999`, and duplicate field numbers fail at parse/check time with `file:line:col` diagnostics.

### 2.3 Deterministic Codegen Compliant with `caiman.toml` Limits

`docs/spec/SIZE_LINTS.md` enforces `max_fn_lines <= 60`, `max_nesting <= 4`, `max_params <= 6`, `max_file_lines <= 500` on packages with `caiman.toml`. `caiman proto` guarantees compliance **without `allow:` escape hatches**:

1. **Per-field helper decomposition:** Each `message M` emits small focused functions (`m_encode`, `m_decode_field`, `m_decode`) keeping every function `<= 45` logical lines and nesting `<= 3`.
2. **File sharding:** Large schemas shard across `<pkg_dir>/<file>_types.cm`, `<pkg_dir>/<file>_codec.cm`, and `<pkg_dir>/<file>_svc.cm` when estimated lines exceed `380` (`< 500`).
3. **Byte-identical output:** Fields, enums, imports, and `exposes` lists are emitted in canonical sorted tag/declaration order with LF line endings, zero timestamps, and zero host paths, verified identical across `aarch64-macos`, `aarch64-linux-gnu`, and `x86_64-linux-gnu`.

---

## 3. `std/h2`: 100% Pure-Caiman HTTP/2 & HPACK

### 3.1 Purity & Package Structure

`std/h2/` is a pure-Caiman Layer-2 package (`layer = 2`, `depends = ["std"]`, `shared = ["std"]`) verified to produce **0 `audit: foreign` rows** under `caiman-proto --audit` (`prototype/src/audit.rs`). Because `std/h2` adds ~50–70 public items across framing, HPACK, flow control, and multiplexer FSM, keeping it in `std/h2/` aligns with `docs/spec/PACKAGES.md` (`max_exposed` split rule).

### 3.2 RFC 9113 9-Byte Binary Framing

```text
+-----------------------------------------------+
|                 Length (24)                   |
+---------------+---------------+---------------+
|   Type (8)    |   Flags (8)   |
+-+-------------+---------------+-------------------------------+
|R|                 Stream Identifier (31)                      |
+=+=============================================================+
|                   Frame Payload (0...)                      ...
+---------------------------------------------------------------+
```

- **Connection Preface (RFC 9113 §3.4):** Client writes / server validates exact 24-octet preface `PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n` followed by initial `SETTINGS` frame (`stream_id == 0`).
- **Frame Types & Validation Rules:**

| Frame Type | Code | Stream ID Rule | Length & Structural Validation |
|---|---|---|---|
| `DATA` | `0x0` | `> 0` (else `PROTOCOL_ERROR`) | Respects `PADDED` (`0x8`): `pad_len < payload_len`; enforces `END_STREAM` (`0x1`). |
| `HEADERS` | `0x1` | `> 0` | Respects `PADDED` (`0x8`), `PRIORITY` (`0x20`, 5-byte dependency/weight skipped, self-dependency rejected), `END_HEADERS` (`0x4`), `END_STREAM` (`0x1`). Missing `END_HEADERS` mandates contiguous `CONTINUATION` frames on same `stream_id`. |
| `PRIORITY` | `0x2` | `> 0` | Payload `== 5` bytes (else `FRAME_SIZE_ERROR`); deprecated in RFC 9113, validated and ignored. |
| `RST_STREAM` | `0x3` | `> 0` | Payload `== 4` bytes (else `FRAME_SIZE_ERROR`); 32-bit error code; transitions stream to `Closed`. |
| `SETTINGS` | `0x4` | `== 0` | `ACK` (`0x1`) requires length `== 0`; else length `% 6 == 0` (`FRAME_SIZE_ERROR`). Enforces `MAX_FRAME_SIZE` in `16_384..=16_777_215` (`PROTOCOL_ERROR`) and `INITIAL_WINDOW_SIZE <= 2_147_483_647` (`FLOW_CONTROL_ERROR`). |
| `PUSH_PROMISE` | `0x5` | `> 0` | Server-to-client push disabled by default (`SETTINGS_ENABLE_PUSH = 0`); client refuses received `PUSH_PROMISE` with `PROTOCOL_ERROR`. |
| `PING` | `0x6` | `== 0` | Payload `== 8` bytes (else `FRAME_SIZE_ERROR`). Non-`ACK` triggers immediate `PING` (`ACK = 0x1`) with identical 8-byte opaque payload. |
| `GOAWAY` | `0x7` | `== 0` | Payload `>= 8` bytes (`last_stream_id` masked 31-bit + 32-bit `error_code` + optional debug bytes). |
| `WINDOW_UPDATE` | `0x8` | `>= 0` | Payload `== 4` bytes (`FRAME_SIZE_ERROR`); 31-bit increment `== 0` is `PROTOCOL_ERROR`; increment overflowing `2^31 - 1` is `FLOW_CONTROL_ERROR`. |
| `CONTINUATION` | `0x9` | `> 0` | Permitted only immediately following `HEADERS` (or `CONTINUATION`) without `END_HEADERS` on matching `stream_id` (`PROTOCOL_ERROR` otherwise). |

### 3.3 Bounded Ring-Buffer HPACK (RFC 7541)

1. **Static Table (RFC 7541 Appendix A):** All 61 immutable `(name, value)` pairs (`1..=61`) stored in constant byte/lookup tables (`0` heap allocations).
2. **Bounded Ring-Buffer Dynamic Table:**
   Dynamic entries (`name_bytes + value_bytes + 32` RFC 7541 §4.1 accounting) live in a fixed-capacity ring buffer backed by two `Bytes` arenas (`meta_ring` storing `(off, name_len, val_len)` + `data_ring` circular byte storage) bounded strictly by negotiated `SETTINGS_HEADER_TABLE_SIZE` (default `4,096` bytes, hard cap `65,536`).
   - Eviction advances the ring tail pointer in `O(1)` per evicted entry with **zero memory compaction or per-header `malloc`**.
   - Dynamic Table Size Update (`001xxxxx`) is valid only at the start of a header block and must not exceed `SETTINGS_HEADER_TABLE_SIZE` (`COMPRESSION_ERROR`).
3. **Representations & Integer/Huffman Codecs:**
   - **Prefix Integer (`5.1`):** Encodes/decodes 4, 5, 6, 7-bit prefix integers up to 31-bit lengths, rejecting varints exceeding `2^31 - 1` or truncated continuation bytes (`COMPRESSION_ERROR`).
   - **Canonical 256-Symbol Huffman Codec (Appendix B):** Static lookup tables for encode (`code`, `bitlen`) and table-driven prefix decode (`EOS` symbol `256` inside data rejected; trailing padding `> 7` bits or not all-`1`s rejected with `COMPRESSION_ERROR`).
   - **Field Representations:** Indexed (`1xxxxxxx`), Literal with Incremental Indexing (`01xxxxxx`), Literal without Indexing (`0000xxxx`), and Literal Never Indexed (`0001xxxx` — used for sensitive headers like `authorization`).
4. **HTTP/2 Field & Pseudo-Header Rules (RFC 9113 §8.2–§8.3):**
   - Pseudo-headers (`:method`, `:scheme`, `:authority`, `:path`, `:status`) must precede regular headers; unknown or duplicate pseudo-headers fail with `PROTOCOL_ERROR`.
   - Rejects uppercase ASCII in field names, `CR`/`LF`/`NUL`/control bytes, and HTTP/1.1 connection-specific headers (`connection`, `keep-alive`, `proxy-connection`, `transfer-encoding`, `upgrade`), plus `te` values other than `"trailers"` (note gRPC requires `te: trailers`).
   - Enforces `SETTINGS_MAX_HEADER_LIST_SIZE` (`sum(name + val + 32)`) before decoding into caller buffers.

### 3.4 Stackless Riverflows, Flow Control, and Bounded Channels

```text
  TCP / TLS Socket (Conn + TlsSession)
     │                          ▲
     ▼                          │
[ h2_reader riverflow ]    [ h2_writer riverflow ]
  - 9B frame parse           - outbound Channel[H2OutFrame]
  - conn/stream FSM          - HPACK encode + chunking
  - HPACK decode             - sends PING ACK, WINDOW_UPDATE
     │                          ▲
     ├─── per-stream bounded ───┘
     │    Channel[H2StreamMsg] (cap = stream_buf_frames)
     ▼
[ 1 Stream = 1 Stackless Riverflow (`spawn`) ]
  - consumes request HEADERS + DATA frames
  - triggers `WINDOW_UPDATE` ONLY as channel items are drained
  - exits cleanly on END_STREAM, RST_STREAM, or cancel(h)
```

1. **1 HTTP/2 Stream = 1 Stackless Riverflow:**
   Each accepted stream spawns one stackless riverflow (`spawn h2_stream_worker(...)`) owning a bounded `Channel` pair (`rx` inbound frames, `tx` outbound frames). Because Caiman riverflows suspend on a small fixed frame (`~192` bytes + local state) rather than OS thread stacks (`524 KiB` on macOS), thousands of concurrent streams coexist with `O(active_streams)` memory.
2. **Channel-Coupled Flow Control (`WINDOW_UPDATE` Backpressure):**
   - A stream's receive window (`SETTINGS_INITIAL_WINDOW_SIZE`, default `65,535` bytes) is tied directly to its bounded `Channel` byte/frame capacity.
   - `h2_reader` decrements the connection and stream receive windows on `DATA` arrival (refusing with `FLOW_CONTROL_ERROR` if `< 0`).
   - `WINDOW_UPDATE` is emitted **only** after the stream riverflow drains bytes from its bounded `Channel` (`recv`), preventing slow application handlers from causing unbounded connection-level buffering.
3. **Stream States & Concurrency Bounds:**
   Tracks `Idle`, `ReservedLocal`, `ReservedRemote`, `Open`, `HalfClosedLocal`, `HalfClosedRemote`, and `Closed` per stream ID in a bounded `mi_`-style open-addressed stream map (`max_concurrent_streams`, default `128`). Odd/even stream ID parity and monotonic `last_stream_id` are strictly enforced (`PROTOCOL_ERROR` on violation).

### 3.5 `h2spec` RFC 9113 Conformance Matrix

| `h2spec` Section | Coverage Scope | Automated Verification |
|---|---|---|
| `http2/3` (Starting HTTP/2) | Client connection preface, initial `SETTINGS` exchange, invalid preface close | Loopback TCP + `h2spec` harness |
| `http2/4` (Frames) | Frame size limits, `DATA`/`HEADERS`/`PRIORITY`/`RST_STREAM`/`SETTINGS`/`PING`/`GOAWAY`/`WINDOW_UPDATE`/`CONTINUATION` payload & stream-ID rules | Dual-engine frame unit tests + `h2spec` |
| `http2/5` (Streams & Mux) | Stream state transitions, odd/even ID parity, `MAX_CONCURRENT_STREAMS` (`REFUSED_STREAM`), closed-stream error handling | FSM unit tests + `h2spec` |
| `http2/6` (Frame Definitions) | Padding errors, `SETTINGS` validation & ACK, `PING` echo, `WINDOW_UPDATE(0)` & overflow, `CONTINUATION` interleaving | Dual-engine + `h2spec` |
| `http2/7` (Error Codes) | Exact `PROTOCOL_ERROR`, `FLOW_CONTROL_ERROR`, `FRAME_SIZE_ERROR`, `STREAM_CLOSED`, `COMPRESSION_ERROR`, `ENHANCE_YOUR_CALM` emission | `h2spec` conformance gate |
| `http2/8` (HTTP Message Exchanges) | Pseudo-headers, uppercase names, forbidden connection headers, `Content-Length` vs `DATA` sum mismatch, trailers (`END_STREAM`) | `h2spec` + `std/h2` corpus |
| `hpack/*` (RFC 7541) | Appendix C raw/Huffman vectors, dynamic table eviction, size updates, EOS/padding rejection | Dual-engine `hpack` unit tests |

### 3.6 Deterministic `--seed` Simulation & Rapid Reset (`CVE-2023-44487`) Containment

Using Caiman's deterministic simulator (`--seed N` / `CAIMAN_SEED=N`, `prototype/src/main.rs:4-7`, `docs/spec/STD_BUILTINS.md` `R-CLK-2`), `std/h2` ships a deterministic fault-injection suite covering **HTTP/2 Rapid Reset (`CVE-2023-44487`)**:

1. **Containment Mechanism:**
   - Every connection maintains a sliding-window / token-bucket reset counter (`rst_budget`, default e.g. `100` resets per `1,000 ms` virtual/monotonic window + `max_cancelled_pending` cap).
   - When a peer opens streams (`HEADERS`) and immediately sends `RST_STREAM(CANCEL)` in a storm, `std/h2`:
     1. Aborts or skips spawning worker work if `RST_STREAM` arrives before dispatch or cancels the stream riverflow immediately.
     2. Charges the connection reset bucket; upon exhaustion, emits `GOAWAY(last_stream_id, ENHANCE_YOUR_CALM = 0xB)` and drains existing healthy streams without unbounded riverflow creation.
2. **Deterministic Verification:**
   - Under `--seed N` (`interp` and `c` engines), a Rapid Reset storm of `10,000` `HEADERS + RST_STREAM` pairs interleaved with `50` legitimate RPC streams produces an identical `trace-hash:`, identical `ENHANCE_YOUR_CALM` trigger point, bounded active stream map size (`<= max_concurrent_streams`), and `0` leaked channels/frames under ASan/LSan.

---

## 4. `std/grpc` & `std/tls` ALPN `h2`

### 4.1 `std/tls/` ALPN `h2` Extension (`B-1050` Follow-Up)

Building on `B-1050` (`std/tls/cm_tls.c`, `std/tls/tls.cm`, `docs/spec/STD_TLS.md`), add ALPN `h2` support without altering `SSL_VERIFY_PEER` invariants (`std/tls/cm_tls.c:111-180`):

| Symbol (`std/tls/tls.cm` / `cm_tls.c`) | Contract |
|---|---|
| `tls_alpn_offer(ctx_or_session, protos_wire): Result[TlsError, Int]` | Calls `SSL_CTX_set_alpn_protos` / `SSL_set_alpn_protos` with wire-format length-prefixed ALPN list (e.g., `"\x02h2\x08http/1.1"`). `std/tls/` checks exact protocol length bounds (`1..=255`). |
| `tls_alpn_select_server(ctx, prefer_h2: Bool): Result[TlsError, Int]` | Registers `SSL_CTX_set_alpn_select_cb` selecting `"h2"` when offered (and optionally falling back to `"http/1.1"` or rejecting with `SSL_TLSEXT_ERR_ALERT_FATAL` if `h2`-only). |
| `tls_alpn_into(s: borrow TlsSession, out: var Bytes): Int` | Calls `SSL_get0_alpn_selected`, copying negotiated protocol (`"h2"` or `"http/1.1"`) into `out`; returns `0` before handshake completion or when no ALPN was negotiated. |

In `std/grpc`, TLS listeners require negotiated ALPN `"h2"` (refusing non-`h2` peers cleanly before reading HTTP/2 preface); plaintext `h2c` (HTTP/2 with prior knowledge) is explicitly selectable only for trusted loopback/internal-mesh listeners.

### 4.2 `std/grpc` Wire Framing, Status Trailers, and Streaming

`std/grpc/` (`layer = 3`, `depends = ["std", "h2", "tls"]`, `shared = ["std", "h2", "tls"]`) implements the gRPC over HTTP/2 protocol with `0` `@foreign` lines inside `std/grpc/`:

1. **5-Byte Length-Prefixed Message Framing:**
   ```text
   +---------------+-----------------------------------------------+
   | Compressed(1) |            Message Length (32-bit BE)         |
   +---------------+-----------------------------------------------+
   |                      Protobuf Payload (N bytes)               |
   +---------------------------------------------------------------+
   ```
   - `compressed == 0`: uncompressed payload passed to `std/protobuf` decoder inside per-message lexical `arena a budget max_msg_bytes { ... }`.
   - `compressed == 1`: refused with `GrpcStatus::Unimplemented` unless a compression handler is enabled.
   - `length > max_recv_message_bytes` (default `4 MiB`): aborts stream with `GrpcStatus::ResourceExhausted` (`8`).
2. **Metadata, Status, and Trailers:**
   - **Request `HEADERS`:** `:method = POST`, `:scheme = https|http`, `:path = /<pkg>.<Service>/<Method>`, `:authority = <host>`, `content-type = application/grpc+proto`, `te = trailers`, optional `grpc-timeout`, and custom ASCII / `-bin` (base64) metadata.
   - **Response `HEADERS` -> `DATA` -> Trailing `HEADERS` (`END_STREAM`):** Initial headers send `:status = 200`, `content-type = application/grpc+proto`; payload frames travel as 5-byte framed `DATA`; trailing `HEADERS` (`END_STREAM`) send `grpc-status` (`0..=16`, `Ok = 0` .. `Unauthenticated = 16`) and percent-encoded `grpc-message` (`http_pct_decode` / UTF-8). Trailers-only error responses (`HEADERS` with `END_STREAM` + `grpc-status`) are handled symmetrically.
3. **Four RPC Streaming Patterns over `std/h2` Channels:**
   - **Unary (`1 -> 1`):** Single request frame in lexical `arena`, single response frame + `grpc-status` trailer.
   - **Server Streaming (`1 -> N`):** Single request decoded, server handler pushes `N` response frames onto bounded `Channel[Bytes]` drained by the stream riverflow; backpressure flows from `std/h2` `WINDOW_UPDATE` directly into `send(tx, msg)`.
   - **Client Streaming (`N -> 1`):** Stream riverflow reads inbound 5-byte frames across `DATA` boundaries, decodes each message in its own per-message lexical `arena`, and emits one response.
   - **Bidirectional Streaming (`N -> M`):** Paired inbound/outbound bounded channels (`Channel[Bytes]`) allowing concurrent independent reads and writes; client `END_STREAM` half-closes inbound while server continues streaming until `grpc-status` trailer.
4. **Deadline Propagation (`grpc-timeout` -> `net_deadline`):**
   - `grpc_parse_timeout_ms(val: borrow Bytes): Option[Int]` parses gRPC timeout grammar (`1..8` ASCII digits + unit `H` hours, `M` minutes, `S` seconds, `m` ms, `u` us, `n` ns) clamped to `1..=1_000_000_000_000` ms (`docs/spec/STD_BUILTINS.md` `R-IO-2` nanosecond safety cap).
   - Server records `deadline_abs_ms = monotonic_ms() + timeout_ms` at request `HEADERS` arrival; outbound downstream calls compute `rem = deadline_abs_ms - monotonic_ms()`, propagate updated `grpc-timeout`, and bracket socket waits with `net_deadline(rem)` / `net_deadline(0)` (`std/httpnet.cm:81-91`).
   - On expiry, server emits `RST_STREAM(CANCEL)` or trailers-only `grpc-status: 4` (`DEADLINE_EXCEEDED`), cancelling the stream riverflow cleanly.

### 4.3 Native `x86_64-linux-gnu` (`Item P4`) Paired Benchmark Plan

Following `DECISIONS.md` `62.3`, `73.1`, `103.54`, and `118.64`/`118.65`:

- **References:** Idiomatic Rust (`tonic` + `prost` + `tokio`) and Go (`google.golang.org/grpc` + `google.golang.org/protobuf`) services running identical schemas (small unary `64 B`, nested `oneof` + `packed` `4 KiB`, server-stream `100 x 1 KiB`, and 64-stream multiplexed TLS+ALPN `h2`).
- **Pre-registered predictions:** Written to `bench/wire_stack/predictions.json` before measuring (`DECISIONS 87.2`), citing the instruction cost model for Caiman `C via gcc -O2` (`DECISIONS 28.2`).
- **Required metrics & provenance (`DECISIONS 73.1`):**
  - Compiler commit SHA, `std/` + benchmark source SHA-256, `gcc -O2` / `rustc` / `go` versions and flags, host CPU/kernel, container/image IDs, build timestamp.
  - Measurements: CPU instructions per RPC (`perf stat` on native `x86_64-linux-gnu` `Item P4`), throughput (RPC/s), p50/p99 latency under open-loop loadgen, allocations per RPC, and peak RSS (`DECISIONS 103.54`).
  - **Claims discipline (`DECISIONS 62.3`):** Report measured paired ratios and bootstrap intervals with host label; allowed framing is `"competitive with Rust tonic / Go grpc-go on <workload> using <X> memory"`, never `"faster than Rust"`.

---

## 5. 14-Item Relay Execution DAG & Traceability Matrix

All 14 items are filed as `status: draft` behind `["B-2136", "B-1050"]` (`gated: after-P3+B-1050`), with `B-2339` also referencing `B-2288` (`PV-1`, `done`).

| Relay ID | Size | Category | Title / Scope | `depends` |
|---|---|---|---|---|
| `B-2339` | `M` | `language-core` | `std/protobuf.cm`: zero-copy proto3 binary wire codec in lexical arena with `oneof` enums & `PV-1` check elimination | `B-2136`, `B-1050`, `B-2288` |
| `B-2340` | `S` | `tooling-devex` | `caiman proto` parser: deterministic proto3 schema, `oneof`, and gRPC service IR parser in `prototype/` | `B-2136`, `B-1050` |
| `B-2341` | `S` | `platform` | `std/h2` framing: 100% pure-Caiman RFC 9113 9-byte binary frame codec and preface validator | `B-2136`, `B-1050` |
| `B-2342` | `S` | `platform` | `std/tls` ALPN `h2`: extend `std/tls/cm_tls.c` and `tls.cm` for `h2` negotiation and dispatch | `B-2136`, `B-1050` |
| `B-2343` | `M` | `tooling-devex` | `caiman proto` codegen: deterministic `.proto` to pure-Caiman `.cm` generator compliant with `caiman.toml` limits | `B-2339`, `B-2340` |
| `B-2344` | `M` | `platform` | `std/h2` HPACK core: RFC 7541 integer codec, static table, and bounded ring-buffer dynamic table | `B-2341` |
| `B-2345` | `S` | `testing` | `protoc` differential suite: byte-exact wire oracle and seeded mutation fuzzing for `std/protobuf` and `caiman proto` | `B-2339`, `B-2343` |
| `B-2346` | `S` | `platform` | `std/h2` HPACK Huffman: RFC 7541 Appendix B canonical encoder/decoder with strict EOS padding checks | `B-2344` |
| `B-2347` | `M` | `platform` | `std/h2` FSM and flow control: RFC 9113 stream lifecycle, `SETTINGS`/`PING`/`GOAWAY`, and `WINDOW_UPDATE` accounting | `B-2341`, `B-2344` |
| `B-2348` | `M` | `platform` | `std/h2` riverflow mux and `h2spec`: 1-stream-1-riverflow multiplexer with channel-coupled flow control and RFC 9113 `h2spec` suite | `B-2346`, `B-2347` |
| `B-2349` | `S` | `testing` | `std/h2` Rapid Reset sim: deterministic `--seed` `CVE-2023-44487` reset-storm containment and `GOAWAY` drain tests | `B-2348` |
| `B-2350` | `M` | `platform` | `std/grpc` framing and unary: 5-byte gRPC frame codec, status trailers, deadline propagation, and unary RPC over `h2`+TLS | `B-2339`, `B-2342`, `B-2348` |
| `B-2351` | `M` | `platform` | `std/grpc` streaming and cancel: server, client, and bidi streaming RPCs over bounded `h2` channels with arena per message | `B-2350` |
| `B-2352` | `M` | `benchmarks` | Wire stack benchmarks: paired native `x86_64-linux-gnu` (`P4`) comparison vs Rust `tonic` and Go `grpc-go` with `DECISIONS 73.1` provenance | `B-2345`, `B-2349`, `B-2351` |
