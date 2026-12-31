# std/grpc_ipc: Pure-Caiman proto3 + gRPC over std/h2 with APM Trailers

Status: current
Area: stdlib
Covers: std/grpc_ipc/caiman.toml, std/grpc_ipc/protobuf.cm, std/grpc_ipc/grpc_wire.cm, std/grpc_ipc/apm_trailer.cm, std/grpc_ipc/batch_wire.cm, prototype/tests/grpc_uds_mtls_apm.rs, prototype/tests/grpc_ipc_batch.rs

One-line child sentence: `std/grpc_ipc` encodes and decodes `proto3` messages, gRPC HTTP/2 frames, deadlines, and APM telemetry trailers in pure Caiman with zero `@foreign` calls.

`std/grpc_ipc` is a nested layer-3 standard-library package (`package = "grpc_ipc"`, `depends = ["std", "h2"]`, `shared = ["std"]`, `0` `@foreign` declarations). Every module executes identically on both the Caiman interpreter and the compiled C back end (`--engine both` and `--run-c --from-mir`).

## 1. Package Layout & Limits

- `std/grpc_ipc/caiman.toml`: declares `layer = 3`, `depends = ["std", "h2"]`, `shared = ["std"]`, `exposes = ["*"]`, and `[limits]` (`max_exposed = 200`, `max_fn_lines = 60`, `max_nesting = 4`, `max_params = 6`, `max_file_lines = 500`).
- `std/grpc_ipc/protobuf.cm`: zero-copy `proto3` wire encoder/decoder, split 64-bit `(hi, lo)` varints, ZigZag (`sint32`/`sint64`), `fixed32`/`fixed64`, length-delimited `Bytes`/`Str` views (`borrow[buf] Slice`), packed repeated varints, `oneof` branch helpers, lexical `arena` buffer helpers (`bytes_new_in`), and depth-bomb protection (`> 64` -> `ProtoError::NestingLimit`).
- `std/grpc_ipc/grpc_wire.cm`: 5-byte gRPC length-prefixed framing (`compressed` byte + 4-byte big-endian length) over `std.h2.frame`, `std.h2.hpack`, and `std.h2.fsm`; HTTP/2 client/server prefaces (`SETTINGS`), unary & server-streaming `HEADERS`/`DATA`/trailers (`:method POST`, `:scheme https`, `:authority`, `:path`, `content-type: application/grpc+proto`, `te: trailers`, `traceparent`, `grpc-timeout`, `grpc-status`, `grpc-message`, `x-caiman-apm`), `grpc-go` `unix://` + `mTLS` wire compatible.
- `std/grpc_ipc/apm_trailer.cm`: compact binary (`"CAPM"` v1), ASCII hex, and single-line JSON encoder/decoder for `GrpcApmSpan` span trees (`span_id`, `parent_span_id`, `trace_id_hi`, `trace_id_lo`, `duration_ns`, `cpu_user_ns`, `allocs_delta`, `bytes_new_delta`, `live_delta`, `flags`).
- `std/grpc_ipc/batch_wire.cm`: zero-allocation unary and repeated-message (`tag = 1`, `wire_type = 2`, byte `0x0a`) batch `proto3` + 5-byte gRPC + HTTP/2 (`std/h2`) `*_into` encoders/decoders and `GrpcBatchWorkspace` index slab (`allocs_delta == 0`, `bytes_new_delta == 0`, `alloc_grow == 0` in steady state), providing both single-`DATA`-frame (`5 + msg_len <= 16,384`) zero-copy views (`grpc_h2_decode_request_into`, `grpc_h2_decode_response_into`) and multi-`DATA`-frame (`> 16,384` bytes) zero-alloc body reassemblers (`grpc_h2_decode_request_body_into`, `grpc_h2_decode_response_body_into`), wire-compatible with `grpc_wire.cm` and RFC 7541 / RFC 9113 decoders.

## 2. Wire & Security Guarantees

| Condition | Result | Guarantee |
|---|---|---|
| Empty or truncated `proto3` varint | `Err(ProtoError::Truncated)` | Non-panicking; zero-copy bounds-checked |
| Overlong (`> 10`-byte) `proto3` varint | `Err(ProtoError::OverlongVarint)` | Rejects byte 10 with continuation bit set |
| 64-bit varint `> 2^64 - 1` | `Err(ProtoError::Overflow)` | Rejects 10th byte value `> 1` |
| `proto3` nesting depth `> 64` | `Err(ProtoError::NestingLimit)` | Enforced by `proto_validate_nested_chain` and `proto_enter_submessage` |
| gRPC payload `> max_msg_len` | `Err(GrpcStatus::ResourceExhausted)` (`8`) | Checked on both encode (`grpc_frame_encode`, `grpc_ipc_encode_unary`, `grpc_batch_pack_proto_into`, `grpc_batch_pack_into`, `grpc_unary_encode_into`, `grpc_batch_encode_into`, `grpc_unary_response_into`, `grpc_batch_response_into`) and decode (`grpc_frame_decode`, `grpc_ipc_decode_request`, `grpc_ipc_decode_unary`, `grpc_ipc_decode_stream_chunk`, `grpc_h2_decode_request_into`, `grpc_h2_decode_response_into`, `grpc_h2_decode_request_body_into`, `grpc_h2_decode_response_body_into`) |
| Insufficient `out` capacity in `*_into` encoders | `Err(GrpcStatus::Internal)` / `false` | Checked via `bytes_cap(out) - bytes_len(out) >= need` before writing so `rt_bytes_grow` never fires (`alloc_grow == 0`) |
| Non-`field_num == 1` or non-`LEN` batch wire field | `Err(ProtoError::InvalidTag` / `InvalidWireType)` | Enforced in zero-alloc `grpc_batch_count`, `grpc_batch_item_span`, and `grpc_batch_unpack_into` |
| Expired `grpc-timeout` (`elapsed_ns >= timeout_ns`) | `Err(GrpcStatus::DeadlineExceeded)` (`4`) | Supports `H`, `M`, `S`, `m`, `u`, `n` units; overflow-safe multiplication |
| Malformed APM trailer magic/hex/JSON | `Err(ApmTrailerError::InvalidMagic` / `InvalidFormat)` | Bounded to `1..=256` spans |

## 3. Public API Summary

- `protobuf.cm`: `ProtoError`, `ProtoU64`, `ProtoVarintRes`, `ProtoIntRes`, `ProtoTag`, `ProtoSpan`, `ProtoFixed64Res`, `proto_encode_varint64`, `proto_decode_varint64`, `proto_i64_to_u64`, `proto_u64_to_i64`, `proto_encode_varint_i64`, `proto_decode_varint_i64`, `proto_zigzag32`, `proto_unzigzag32`, `proto_zigzag64`, `proto_unzigzag64`, `proto_encode_fixed32`, `proto_decode_fixed32`, `proto_encode_fixed64`, `proto_decode_fixed64`, `proto_encode_tag`, `proto_decode_tag`, `proto_encode_bytes`, `proto_encode_str`, `proto_decode_len_span`, `proto_span_slice`, `proto_decode_str`, `proto_encode_packed_varints`, `proto_decode_packed_varints`, `proto_oneof_match_field`, `proto_oneof_select_last`, `proto_skip_field`, `proto_enter_submessage`, `proto_validate_nested_chain`, `proto_arena_reserve`, `proto_arena_decode_bytes`.
- `grpc_wire.cm`: `GrpcStatus`, `GrpcError`, `GrpcFrame`, `GrpcCallMeta`, `GrpcRespMeta`, `GrpcReqDecoded`, `grpc_status_code`, `grpc_status_from_code`, `grpc_frame_encode`, `grpc_frame_decode`, `grpc_frame_decode_bounded`, `grpc_parse_timeout_ns`, `grpc_check_deadline`, `grpc_format_timeout`, `grpc_h2_client_preface`, `grpc_h2_server_preface`, `grpc_ipc_encode_unary`, `grpc_ipc_encode_response_headers`, `grpc_ipc_encode_data_frame`, `grpc_ipc_encode_trailers`, `grpc_ipc_encode_unary_response`, `grpc_ipc_encode_trailers_only`, `grpc_ipc_decode_request`, `grpc_ipc_decode_unary`, `grpc_ipc_decode_unary_deadline`, `grpc_ipc_decode_stream_chunk`.
- `apm_trailer.cm`: `ApmTrailerError`, `GrpcApmSpan`, `grpc_apm_spans_new`, `grpc_apm_spans_len`, `grpc_apm_spans_push`, `grpc_apm_spans_get`, `grpc_apm_sum_live_delta`, `grpc_apm_pack_spans`, `grpc_apm_unpack_spans`, `grpc_apm_pack_hex`, `grpc_apm_unpack_hex`, `grpc_apm_pack_json`, `grpc_apm_unpack_json`.
- `batch_wire.cm`: `GrpcBatchWorkspace`, `GrpcFastView`, `grpc_batch_workspace_new`, `grpc_batch_ws_clear`, `grpc_batch_ws_add`, `grpc_batch_ws_count`, `grpc_batch_ws_span`, `grpc_batch_proto_size`, `grpc_batch_pack_proto_into`, `grpc_batch_pack_into`, `grpc_batch_count`, `grpc_batch_item_span`, `grpc_batch_unpack_into`, `grpc_h2_client_preface_into`, `grpc_h2_server_preface_into`, `grpc_h2_prepare_req_headers_into`, `grpc_h2_prepare_resp_headers_into`, `grpc_h2_prepare_trailers_into`, `grpc_unary_encode_into`, `grpc_batch_encode_into`, `grpc_unary_response_into`, `grpc_batch_response_into`, `grpc_h2_wire_ready`, `grpc_h2_decode_request_into`, `grpc_h2_decode_response_into`, `grpc_h2_decode_request_body_into`, `grpc_h2_decode_response_body_into`.

## 4. Verification

- `caiman-proto test --json std/grpc_ipc/protobuf.cm`
- `caiman-proto test --json std/grpc_ipc/grpc_wire.cm`
- `caiman-proto test --json std/grpc_ipc/apm_trailer.cm`
- `caiman-proto test --json std/grpc_ipc/batch_wire.cm`
- `CAIMAN_LINT=deny caiman-proto test std/grpc_ipc/protobuf.cm std/grpc_ipc/grpc_wire.cm std/grpc_ipc/apm_trailer.cm std/grpc_ipc/batch_wire.cm --engine both --sanitize`
- `cargo test --test grpc_uds_mtls_apm` (verifies both-engine unit parity, `live == 0` in C, and interpreter vs `--run-c --from-mir` agreement).
- `cargo test --test grpc_ipc_batch` (verifies `batch_wire.cm` dual-engine unit parity, 20-message batch + malformed input parity across `interp` and `--run-c --from-mir`, 500-iteration steady-state `alloc_grow == 0` / `allocs_delta == 0` / `bytes_new_delta == 0`, and two-process `AF_UNIX` `0600` + TLS 1.3 mTLS `h2` unary sub-150us `p50` latency + 20-message batch RPCs).
