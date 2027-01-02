# Answer an HTTP/2 request in memory and stream server-sent events

Status: current
Area: recipes
Covers: examples/recipes, std/h2_server/conn_driver.cm, std/sse/hub.cm, tools/check_recipes.py
Tags: http2, sse, effects, channels, riverflows
Goal: drive an HTTP/2 request and response in memory and fan one server-sent event out to a subscriber
Guide: 3, 9, 10, 11
Wrong: examples/recipes/038-tls13-http2-server-and-sse.wrong.cm

## Program

Feed the `std/h2_server` connection driver a request as bytes, answer it into a second buffer, then push one event through an `std/sse` hub and read it from the subscriber's channel.

TLS 1.3 termination is not shown, and no socket is opened. A recipe has to run on the interpreter and on the C engine, the interpreter has no sockets (`tcp_listen` and `tcp_accept` return an `IoError` there), and a certificate or key would have to come from a file outside the program. Everything above the socket runs here: the client preface, `SETTINGS`, HPACK, stream admission, the response `HEADERS` and `DATA` frames, the SSE codec, and the hub fan-out with its end-of-stream sentinel. `sse_serve_sub`, the step that writes those frames to a connection, needs `Net` and is not part of this program; the frame it would write is the one whose length is printed.

Source: `examples/recipes/038-tls13-http2-server-and-sse.cm`
```
// Recipe 038: answer an HTTP/2 request with the in-memory `std/h2_server` connection driver and stream server-sent
// events with `std/sse`. No socket and no TLS: the driver is fed a byte buffer and writes its frames into another one,
// so the same program runs on the interpreter and on the C engine.
import std.data;
import std.h2.frame;
import std.h2.hpack;
import std.h2_server.stream_io;
import std.h2_server.conn_driver;
import std.sse.codec;
import std.sse.hub;

// HPACK-encodes one header list into a header block (an empty block when the encoder refuses).
fn header_block(names: borrow Bytes, vals: borrow Bytes): Bytes {
    var enc = hpack_table_new(0, 8192);
    var hb = bytes_with_cap(64);
    if hpack_encode_headers(enc, names, vals, hb) { hb } else { bytes_new(0) }
}

pub fn main() with Suspend, Clock, Spawn {
    // 1. A GET /events request that asks for text/event-stream, as bytes on the wire.
    var ns = vb_new(64);
    var vs = vb_new(64);
    discard vb_push(ns, bytes_from_str(":method"));
    discard vb_push(vs, bytes_from_str("GET"));
    discard vb_push(ns, bytes_from_str(":scheme"));
    discard vb_push(vs, bytes_from_str("https"));
    discard vb_push(ns, bytes_from_str(":path"));
    discard vb_push(vs, bytes_from_str("/events"));
    discard vb_push(ns, bytes_from_str("accept"));
    discard vb_push(vs, bytes_from_str("text/event-stream"));
    var wire = bytes_with_cap(256);
    discard h2_encode_preface(wire);
    discard h2_encode_frame(wire, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, 1, header_block(ns, vs));

    // 2. The connection driver consumes the chunk: preface, SETTINGS, HPACK, one admitted stream.
    let cfg = h2_server_cfg_default(H2TransportMode::CleartextTrustedMesh);
    var conn = match h2_conn_driver_new(cfg, 1000) { Ok(c) => c, Err(_) => { print("bad cfg"); return {}; } };
    var out_wire = bytes_with_cap(256);
    var out_reqs = vb_new(64);
    let frames = match h2_conn_step_wire_chunk(conn, wire, 1000, out_wire, out_reqs) { Ok(n) => n, Err(_) => -1 };
    print("frames", frames, "admitted", vb_len(out_reqs));

    // 3. Take the request, encode one SSE event and answer with HEADERS + DATA frames.
    let tx_ch: Channel[Bytes] = channel(4, Block);
    match h2_conn_take_req(conn, tx_ch) {
        None => { print("no request"); },
        Some(req) => {
            print("stream", req.stream_id, "sse", req.is_sse);
            var ev = bytes_with_cap(64);
            let n = match sse_event_encode(ev, 1, bytes_from_str("tick"), bytes_from_str("hello")) { Ok(v) => v, Err(_) => -1 };
            var rns = vb_new(32);
            var rvs = vb_new(32);
            discard vb_push(rns, bytes_from_str(":status"));
            discard vb_push(rvs, bytes_from_str("200"));
            discard vb_push(rns, bytes_from_str("content-type"));
            discard vb_push(rvs, bytes_from_str("text/event-stream"));
            var resp = bytes_with_cap(128);
            let sent = h2_send_response_parts(req.stream_id, header_block(rns, rvs), ev, true, resp);
            print("event_bytes", n, "sent", sent, "resp_bytes", bytes_len(resp));
            h2_conn_close_stream_local(conn, req.stream_id);
        },
    }
    let tel = h2_conn_telemetry(conn);
    print("open", tel.open_streams, "last_peer_sid", tel.last_peer_sid, "goaway", tel.goaway_sent);

    // 4. The SSE hub: one subscriber, one broadcast, then a graceful stop that ends the stream with a sentinel.
    let hub = sse_hub_new(4);
    let rx = match sse_hub_subscribe(hub) { Ok(c) => c, Err(_) => { print("subscribe failed"); return {}; } };
    discard sse_hub_broadcast(hub, 2, bytes_from_str("tick"), bytes_from_str("world"));
    let frame = recv(rx);
    print("sub_frame_bytes", bytes_len(frame));
    sse_hub_stop(hub);
    let sentinel = recv(rx);
    print("sentinel_bytes", bytes_len(sentinel));
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/038-tls13-http2-server-and-sse.expected`
```
frames 1 admitted 1
stream 1 sse true
event_bytes 28 sent true resp_bytes 61
open 0 last_peer_sid 1 goaway false
sub_frame_bytes 34
sentinel_bytes 0
```

## Why it is safe

- `header_block` reads its two header lists as `borrow Bytes` and returns a fresh owned block, so the caller keeps both lists.
- `main` declares `with Suspend, Clock, Spawn`: the hub spawns its own riverflow and the program blocks on channels, and the driver itself is pure.
- `h2_conn_take_req` moves the admitted request out of the connection and `h2_conn_close_stream_local` gives the slot back, so `open` is `0` at the end.
- No printed number comes from a clock: the driver's `now_ms` is the constant `1000`, and the hub's own clock use never reaches the output.

## Wrong attempt

The hub starts a riverflow, so `main` has to declare `Spawn`. Left out:

Wrong source: `examples/recipes/038-tls13-http2-server-and-sse.wrong.cm`
```
// Recipe 038: answer an HTTP/2 request with the in-memory `std/h2_server` connection driver and stream server-sent
// events with `std/sse`. No socket and no TLS: the driver is fed a byte buffer and writes its frames into another one,
// so the same program runs on the interpreter and on the C engine.
import std.data;
import std.h2.frame;
import std.h2.hpack;
import std.h2_server.stream_io;
import std.h2_server.conn_driver;
import std.sse.codec;
import std.sse.hub;

// HPACK-encodes one header list into a header block (an empty block when the encoder refuses).
fn header_block(names: borrow Bytes, vals: borrow Bytes): Bytes {
    var enc = hpack_table_new(0, 8192);
    var hb = bytes_with_cap(64);
    if hpack_encode_headers(enc, names, vals, hb) { hb } else { bytes_new(0) }
}

pub fn main() with Suspend, Clock {
    // 1. A GET /events request that asks for text/event-stream, as bytes on the wire.
    var ns = vb_new(64);
    var vs = vb_new(64);
    discard vb_push(ns, bytes_from_str(":method"));
    discard vb_push(vs, bytes_from_str("GET"));
    discard vb_push(ns, bytes_from_str(":scheme"));
    discard vb_push(vs, bytes_from_str("https"));
    discard vb_push(ns, bytes_from_str(":path"));
    discard vb_push(vs, bytes_from_str("/events"));
    discard vb_push(ns, bytes_from_str("accept"));
    discard vb_push(vs, bytes_from_str("text/event-stream"));
    var wire = bytes_with_cap(256);
    discard h2_encode_preface(wire);
    discard h2_encode_frame(wire, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, 1, header_block(ns, vs));

    // 2. The connection driver consumes the chunk: preface, SETTINGS, HPACK, one admitted stream.
    let cfg = h2_server_cfg_default(H2TransportMode::CleartextTrustedMesh);
    var conn = match h2_conn_driver_new(cfg, 1000) { Ok(c) => c, Err(_) => { print("bad cfg"); return {}; } };
    var out_wire = bytes_with_cap(256);
    var out_reqs = vb_new(64);
    let frames = match h2_conn_step_wire_chunk(conn, wire, 1000, out_wire, out_reqs) { Ok(n) => n, Err(_) => -1 };
    print("frames", frames, "admitted", vb_len(out_reqs));

    // 3. Take the request, encode one SSE event and answer with HEADERS + DATA frames.
    let tx_ch: Channel[Bytes] = channel(4, Block);
    match h2_conn_take_req(conn, tx_ch) {
        None => { print("no request"); },
        Some(req) => {
            print("stream", req.stream_id, "sse", req.is_sse);
            var ev = bytes_with_cap(64);
            let n = match sse_event_encode(ev, 1, bytes_from_str("tick"), bytes_from_str("hello")) { Ok(v) => v, Err(_) => -1 };
            var rns = vb_new(32);
            var rvs = vb_new(32);
            discard vb_push(rns, bytes_from_str(":status"));
            discard vb_push(rvs, bytes_from_str("200"));
            discard vb_push(rns, bytes_from_str("content-type"));
            discard vb_push(rvs, bytes_from_str("text/event-stream"));
            var resp = bytes_with_cap(128);
            let sent = h2_send_response_parts(req.stream_id, header_block(rns, rvs), ev, true, resp);
            print("event_bytes", n, "sent", sent, "resp_bytes", bytes_len(resp));
            h2_conn_close_stream_local(conn, req.stream_id);
        },
    }
    let tel = h2_conn_telemetry(conn);
    print("open", tel.open_streams, "last_peer_sid", tel.last_peer_sid, "goaway", tel.goaway_sent);

    // 4. The SSE hub: one subscriber, one broadcast, then a graceful stop that ends the stream with a sentinel.
    let hub = sse_hub_new(4);
    let rx = match sse_hub_subscribe(hub) { Ok(c) => c, Err(_) => { print("subscribe failed"); return {}; } };
    discard sse_hub_broadcast(hub, 2, bytes_from_str("tick"), bytes_from_str("world"));
    let frame = recv(rx);
    print("sub_frame_bytes", bytes_len(frame));
    sse_hub_stop(hub);
    let sentinel = recv(rx);
    print("sentinel_bytes", bytes_len(sentinel));
}
```

The compiler stops with the same message on both engines:

Message: `examples/recipes/038-tls13-http2-server-and-sse.wrong.expected_err`
```
error[E0301]: function `main` uses effect `Spawn` it did not declare (via call to `sse_hub_new`) at line 67
help: add `with Spawn` to `main` or move the call out of it
```

## Fix

Declare the effect on `main`:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -16,7 +16,7 @@
     if hpack_encode_headers(enc, names, vals, hb) { hb } else { bytes_new(0) }
 }
 
-pub fn main() with Suspend, Clock {
+pub fn main() with Suspend, Clock, Spawn {
     // 1. A GET /events request that asks for text/event-stream, as bytes on the wire.
     var ns = vb_new(64);
     var vs = vb_new(64);
```

## See also

- [Str, Bytes and slices](../spec/LANGUAGE_GUIDE.md) (guide section 3)
- [Effects](../spec/LANGUAGE_GUIDE.md) (guide section 9)
- [Riverflows (`spawn`)](../spec/LANGUAGE_GUIDE.md) (guide section 10)
- [Channels, producer/consumer, cancellation](../spec/LANGUAGE_GUIDE.md) (guide section 11)
