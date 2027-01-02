# Stream gRPC messages in memory and encode them with the protobuf codec

Status: current
Area: recipes
Covers: examples/recipes, std/grpc_net/loopback.cm, std/grpc_ipc/protobuf.cm, tools/check_recipes.py
Tags: grpc, protobuf, streaming, channels, effects
Goal: frame, split and reassemble gRPC messages in memory and read them back with the protobuf codec
Guide: 3, 6, 9, 11
Wrong: examples/recipes/039-grpc-streaming-and-proto-codec.wrong.cm

## Program

The `std/grpc_net` loopback transport runs gRPC without a socket: it frames a protobuf message, splits the stream at a fixed chunk size, reassembles it, and hands both directions over channels. The program encodes a two-field message with `std/grpc_ipc/protobuf.cm`, round-trips it through the transport, sends two messages on a server stream and reads two from a client stream.

`grpc_loopback_unary` and the four RPC-mode helpers are not used. They run the five-phase middleware, which needs `Foreign[Crypto]` and `Foreign[CryptoExt]`; the interpreter has no stand-in body for a foreign function and stops with `foreign function ... has no stand-in body; run it with --run-c`, so a recipe that both engines run cannot call them. What runs here is the transport itself (`grpc_loopback_wire_roundtrip`, `grpc_loopback_open_tx`, `grpc_loopback_finish_tx`, `grpc_loopback_open_rx`), the stream helpers of `std/grpc_net/streaming.cm`, and the protobuf codec. The simulation is fixed (`seed: 42`, `chunk_split: 3`, no drops, no injected reset), so the trace hash is the same number on both engines.

Measured with `CAIMAN_STATS=1` on the C engine at commit 74fc2032, the program takes 161 allocations and copies 1896 bytes as written versus 161 allocations and 1896 copied bytes with one more `ping_seq` read; the interpreter prints no stats (unverified there).

Source: `examples/recipes/039-grpc-streaming-and-proto-codec.cm`
```
// Recipe 039: run gRPC in memory. The `std/grpc_net` loopback transport frames a protobuf message into HTTP/2 `DATA`
// frames, splits the stream at a fixed chunk size, reassembles it, and streams both ways over channels. No socket.
import std.data;
import std.ctx.ctx;
import std.grpc_ipc.protobuf;
import std.grpc_ipc.grpc_wire;
import std.grpc_net.status;
import std.grpc_net.streaming;
import std.grpc_net.loopback;

// A two-field protobuf message: field 1 is a string, field 2 a varint (wire type 0).
fn ping_encode(msg: Str, seq: Int): Bytes {
    var out = bytes_with_cap(32);
    discard proto_encode_str(out, 1, msg);
    discard proto_encode_tag(out, 2, 0);
    discard proto_encode_varint_i64(out, seq);
    out
}

// Walks every tag of an encoded message and returns the value of field 2 (`-1` when the bytes do not decode).
fn ping_seq(buf: borrow Bytes): Int {
    var pos = 0;
    var seq = 0;
    while pos < bytes_len(buf) {
        let tag = match proto_decode_tag(buf, pos) { Ok(t) => t, Err(_) => { return -1; } };
        if tag.wire_type == 2 {
            let sp = match proto_decode_len_span(buf, tag.next_pos) { Ok(s) => s, Err(_) => { return -1; } };
            pos = sp.next_pos;
        } else {
            let v = match proto_decode_varint_i64(buf, tag.next_pos) { Ok(r) => r, Err(_) => { return -1; } };
            if tag.field_num == 2 { seq = v.val; }
            pos = v.next_pos;
        }
    }
    seq
}

pub fn main() with Suspend, Clock, Spawn {
    let sim = GrpcLoopbackSimConfig { seed: 42, chunk_split: 3, drop_rate_ppm: 0, inject_rst_at_msg: 0, rtt_ms: 1, deadline_ms: 0, is_mtls: false };
    var lb = grpc_loopback_new(sim);
    let ctx = ctx_background();

    // 1. The protobuf codec: encode, then decode field by field.
    let req = ping_encode("hi", 7);
    let tag = match proto_decode_tag(req, 0) { Ok(t) => t, Err(_) => { print("bad tag"); return {}; } };
    let sp = match proto_decode_len_span(req, tag.next_pos) { Ok(s) => s, Err(_) => { print("bad length"); return {}; } };
    let msg = match proto_decode_str(req, sp.off, sp.len) { Ok(s) => s, Err(_) => "?" };
    print("proto_bytes", bytes_len(req), "msg", msg, "seq", ping_seq(req));

    // 2. A unary call: gRPC framing plus HTTP/2 framing, split into 3-byte chunks and reassembled in memory.
    match grpc_loopback_wire_roundtrip(lb, "/echo.v1.EchoSvc/GetPing", req) {
        Ok(back) => print("unary_bytes", bytes_len(back), "same", bytes_eq(back, 0, req, 0, bytes_len(req))),
        Err(_) => print("unary failed"),
    }

    // 3. Server streaming: two response messages go out on the send stream and come back as a slab.
    let tp = grpc_loopback_open_tx();
    discard grpc_server_send_bytes(tp.tx, ctx, ping_encode("a", 1));
    discard grpc_server_send_bytes(tp.tx, ctx, ping_encode("b", 2));
    let summary = grpc_server_send_summary(tp.tx);
    match grpc_loopback_finish_tx(lb, tp, Ok(summary)) {
        Ok(slab) => print("server_stream_msgs", vb_len(slab), "frames", summary.frames_sent),
        Err(_) => print("server stream failed"),
    }

    // 4. Client streaming: two request messages are pre-loaded on the receive stream and read one by one.
    var reqs = vb_new(64);
    discard vb_push(reqs, ping_encode("c", 3));
    discard vb_push(reqs, ping_encode("d", 4));
    let rx = grpc_loopback_open_rx(lb, reqs);
    var count = 0;
    var seq_sum = 0;
    var active = true;
    while active {
        match grpc_server_recv_bytes(rx, ctx) {
            Ok(it) => {
                if !it.has_msg { active = false; } else {
                    count = count + 1;
                    seq_sum = seq_sum + ping_seq(it.msg);
                }
            },
            Err(_) => { active = false; },
        }
    }
    print("client_stream_msgs", count, "seq_sum", seq_sum);
    print("trace_hash", grpc_loopback_trace_hash(lb));
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/039-grpc-streaming-and-proto-codec.expected`
```
proto_bytes 6 msg hi seq 7
unary_bytes 6 same true
server_stream_msgs 2 frames 2
client_stream_msgs 2 seq_sum 7
trace_hash 1392456688
```

## Why it is safe

- `ping_encode` returns an owned `Bytes` and `ping_seq` only reads through `borrow Bytes`, so no buffer is copied twice.
- `main` declares `with Suspend, Clock, Spawn`: the loopback send stream is drained by a riverflow and both stream helpers block on channels.
- Every `Result` is matched, so a decode failure becomes a value (`-1`, `"?"` or a printed line) and never a crash.
- The trace hash is a pure function of the fixed simulation settings and the payloads, so it cannot differ between the two engines.

## Wrong attempt

The round trip returns a `Result`; using it as if it were the payload:

Wrong source: `examples/recipes/039-grpc-streaming-and-proto-codec.wrong.cm`
```
// Recipe 039: run gRPC in memory. The `std/grpc_net` loopback transport frames a protobuf message into HTTP/2 `DATA`
// frames, splits the stream at a fixed chunk size, reassembles it, and streams both ways over channels. No socket.
import std.data;
import std.ctx.ctx;
import std.grpc_ipc.protobuf;
import std.grpc_ipc.grpc_wire;
import std.grpc_net.status;
import std.grpc_net.streaming;
import std.grpc_net.loopback;

// A two-field protobuf message: field 1 is a string, field 2 a varint (wire type 0).
fn ping_encode(msg: Str, seq: Int): Bytes {
    var out = bytes_with_cap(32);
    discard proto_encode_str(out, 1, msg);
    discard proto_encode_tag(out, 2, 0);
    discard proto_encode_varint_i64(out, seq);
    out
}

// Walks every tag of an encoded message and returns the value of field 2 (`-1` when the bytes do not decode).
fn ping_seq(buf: borrow Bytes): Int {
    var pos = 0;
    var seq = 0;
    while pos < bytes_len(buf) {
        let tag = match proto_decode_tag(buf, pos) { Ok(t) => t, Err(_) => { return -1; } };
        if tag.wire_type == 2 {
            let sp = match proto_decode_len_span(buf, tag.next_pos) { Ok(s) => s, Err(_) => { return -1; } };
            pos = sp.next_pos;
        } else {
            let v = match proto_decode_varint_i64(buf, tag.next_pos) { Ok(r) => r, Err(_) => { return -1; } };
            if tag.field_num == 2 { seq = v.val; }
            pos = v.next_pos;
        }
    }
    seq
}

pub fn main() with Suspend, Clock, Spawn {
    let sim = GrpcLoopbackSimConfig { seed: 42, chunk_split: 3, drop_rate_ppm: 0, inject_rst_at_msg: 0, rtt_ms: 1, deadline_ms: 0, is_mtls: false };
    var lb = grpc_loopback_new(sim);
    let ctx = ctx_background();

    // 1. The protobuf codec: encode, then decode field by field.
    let req = ping_encode("hi", 7);
    let tag = match proto_decode_tag(req, 0) { Ok(t) => t, Err(_) => { print("bad tag"); return {}; } };
    let sp = match proto_decode_len_span(req, tag.next_pos) { Ok(s) => s, Err(_) => { print("bad length"); return {}; } };
    let msg = match proto_decode_str(req, sp.off, sp.len) { Ok(s) => s, Err(_) => "?" };
    print("proto_bytes", bytes_len(req), "msg", msg, "seq", ping_seq(req));

    // 2. A unary call: gRPC framing plus HTTP/2 framing, split into 3-byte chunks and reassembled in memory.
    let back = grpc_loopback_wire_roundtrip(lb, "/echo.v1.EchoSvc/GetPing", req);
    print("unary_bytes", bytes_len(back));

    // 3. Server streaming: two response messages go out on the send stream and come back as a slab.
    let tp = grpc_loopback_open_tx();
    discard grpc_server_send_bytes(tp.tx, ctx, ping_encode("a", 1));
    discard grpc_server_send_bytes(tp.tx, ctx, ping_encode("b", 2));
    let summary = grpc_server_send_summary(tp.tx);
    match grpc_loopback_finish_tx(lb, tp, Ok(summary)) {
        Ok(slab) => print("server_stream_msgs", vb_len(slab), "frames", summary.frames_sent),
        Err(_) => print("server stream failed"),
    }

    // 4. Client streaming: two request messages are pre-loaded on the receive stream and read one by one.
    var reqs = vb_new(64);
    discard vb_push(reqs, ping_encode("c", 3));
    discard vb_push(reqs, ping_encode("d", 4));
    let rx = grpc_loopback_open_rx(lb, reqs);
    var count = 0;
    var seq_sum = 0;
    var active = true;
    while active {
        match grpc_server_recv_bytes(rx, ctx) {
            Ok(it) => {
                if !it.has_msg { active = false; } else {
                    count = count + 1;
                    seq_sum = seq_sum + ping_seq(it.msg);
                }
            },
            Err(_) => { active = false; },
        }
    }
    print("client_stream_msgs", count, "seq_sum", seq_sum);
    print("trace_hash", grpc_loopback_trace_hash(lb));
}
```

The compiler stops with the same message on both engines (the three warnings before it come from importing `std/grpc_net`):

Message: `examples/recipes/039-grpc-streaming-and-proto-codec.wrong.expected_err`
```
warning[W1504]: package `grpc_net` depends on 12 packages (fan-out limit 6)
warning[W1505]: package `std` has 743 top-level items (limit 400)
warning[W1503]: package `std` is depended on by 10 packages (fan-in limit 8)
error[E1401]: type mismatch: expected Bytes, found Result[GrpcNetError, unique Bytes] at line 52
help: give a value of type Bytes here, or change what it is used for
```

## Fix

Match the `Result` and read the payload from the `Ok` arm:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -48,8 +48,10 @@
     print("proto_bytes", bytes_len(req), "msg", msg, "seq", ping_seq(req));
 
     // 2. A unary call: gRPC framing plus HTTP/2 framing, split into 3-byte chunks and reassembled in memory.
-    let back = grpc_loopback_wire_roundtrip(lb, "/echo.v1.EchoSvc/GetPing", req);
-    print("unary_bytes", bytes_len(back));
+    match grpc_loopback_wire_roundtrip(lb, "/echo.v1.EchoSvc/GetPing", req) {
+        Ok(back) => print("unary_bytes", bytes_len(back), "same", bytes_eq(back, 0, req, 0, bytes_len(req))),
+        Err(_) => print("unary failed"),
+    }
 
     // 3. Server streaming: two response messages go out on the send stream and come back as a slab.
     let tp = grpc_loopback_open_tx();
```

## See also

- [Str, Bytes and slices](../spec/LANGUAGE_GUIDE.md) (guide section 3)
- [Result, `?` and errors](../spec/LANGUAGE_GUIDE.md) (guide section 6)
- [Effects](../spec/LANGUAGE_GUIDE.md) (guide section 9)
- [Channels, producer/consumer, cancellation](../spec/LANGUAGE_GUIDE.md) (guide section 11)
