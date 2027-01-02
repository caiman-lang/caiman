# Pick a pooled connection with P2C and drain it with GOAWAY, in memory

Status: current
Area: recipes
Covers: examples/recipes, std/grpc_net/client_pool.cm, std/h2_server/conn_driver.cm, tools/check_recipes.py
Tags: grpc, pool, load-balancing, http2, goaway
Goal: choose a pooled connection deterministically and run the two-phase GOAWAY drain without a socket
Guide: 6, 8, 17
Wrong: examples/recipes/040-grpc-channel-pool-p2c-and-goaway.wrong.cm

## Program

The pool's connect path opens sockets and a TLS session, and the interpreter has no sockets, so it is not part of this recipe. The two halves that decide and drain do run in memory.

`grpc_pool_p2c_pick` is the Power-of-Two-Choices selector: it drops every slot that is unhealthy, draining or full, draws two of the rest from its generator and returns the one with fewer active streams. It is not a global minimum, which is why slot 2 (15 active) can win while slot 3 (2 active) is idle. The same seed gives the same pick and the same advanced generator, and a draining slot is never a candidate. `grpc_pool_backoff_ms` is the jittered reconnect backoff, clamped to 50..2000 ms.

The drain shown is the server side of RFC 9113: `h2_conn_begin_drain_phase1` writes `GOAWAY(2^31-1, NO_ERROR)` plus a `PING`, and `h2_conn_advance_drain_phase2` writes the second `GOAWAY` carrying the last peer stream id once the matching `PING ACK` arrives. The last two lines are the batch decoder's frame check: a `GOAWAY` on stream 0 is a well-formed frame, one on a stream is refused.

Source: `examples/recipes/040-grpc-channel-pool-p2c-and-goaway.cm`
```
// Recipe 040: pick a pooled connection with Power-of-Two-Choices and drain a connection with the two-phase
// GOAWAY + PING handshake, both in memory. `grpc_pool_connect` is not called: it opens sockets and a TLS session.
import std.data;
import std.h2.frame;
import std.h2.hpack;
import std.h2_server.stream_io;
import std.h2_server.conn_driver;
import std.grpc_ipc.batch_wire;
import std.grpc_net.client_pool;

pub fn main() {
    // 1. The pool defaults.
    let cfg = grpc_pool_cfg_default("127.0.0.1", 443, H2TransportMode::TlsAlpnH2, 0);
    print("conns", cfg.conns_per_endpoint, "max_streams", cfg.max_streams_per_conn, "keepalive_ms", cfg.keepalive_ping_ms);

    // 2. Power-of-Two-Choices over four slots: slot 1 is draining, so it is never a candidate.
    let healthy = [1, 1, 1, 1];
    let draining = [0, 1, 0, 0];
    let active = [20, 0, 15, 2];
    var rng = 42;
    let first = grpc_pool_p2c_pick(healthy, draining, active, 100, rng);
    print("first_pick", first, "rng", rng);
    var rng2 = 42;
    let again = grpc_pool_p2c_pick(healthy, draining, active, 100, rng2);
    print("same_seed", again, "rng", rng2);
    var draining_picks = 0;
    var i = 0;
    while i < 64 {
        if grpc_pool_p2c_pick(healthy, draining, active, 100, rng) == 1 { draining_picks = draining_picks + 1; }
        i = i + 1;
    }
    print("draining_picks", draining_picks);
    print("none_healthy", grpc_pool_p2c_pick([0, 1], [0, 1], [0, 0], 100, rng));
    print("backoff", grpc_pool_backoff_ms(0, 99), grpc_pool_backoff_ms(3, 99));

    // 3. The server side of a drain: one open stream, then GOAWAY(2^31-1) + PING, then GOAWAY(last_peer_sid).
    let scfg = h2_server_cfg_default(H2TransportMode::CleartextTrustedMesh);
    var conn = match h2_conn_driver_new(scfg, 1000) { Ok(c) => c, Err(_) => { print("bad cfg"); return {}; } };
    var ns = vb_new(32);
    var vs = vb_new(32);
    discard vb_push(ns, bytes_from_str(":method"));
    discard vb_push(vs, bytes_from_str("POST"));
    discard vb_push(ns, bytes_from_str(":scheme"));
    discard vb_push(vs, bytes_from_str("https"));
    discard vb_push(ns, bytes_from_str(":path"));
    discard vb_push(vs, bytes_from_str("/echo.v1.EchoSvc/GetPing"));
    var enc = hpack_table_new(0, 8192);
    var hb = bytes_with_cap(64);
    discard hpack_encode_headers(enc, ns, vs, hb);
    var wire = bytes_with_cap(256);
    discard h2_encode_preface(wire);
    discard h2_encode_frame(wire, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, 1, hb);
    var pre = bytes_with_cap(64);
    var reqs = vb_new(32);
    let frames = match h2_conn_step_wire_chunk(conn, wire, 1000, pre, reqs) { Ok(n) => n, Err(_) => -1 };
    print("frames", frames, "admitted", vb_len(reqs));
    var ping = bytes_new(8);
    bytes_put_be(ping, 0, 8, 1);
    var out1 = bytes_with_cap(64);
    let p1 = h2_conn_begin_drain_phase1(conn, ping, out1);
    var out1b = bytes_with_cap(64);
    let p1b = h2_conn_begin_drain_phase1(conn, ping, out1b);
    var out2 = bytes_with_cap(64);
    let p2 = h2_conn_advance_drain_phase2(conn, ping, 1, out2);
    let tel = h2_conn_telemetry(conn);
    print("phase1", p1, "wire", bytes_len(out1), "again", p1b, "phase2", p2, "wire2", bytes_len(out2));
    print("goaway", tel.goaway_sent, "last_peer_sid", tel.last_peer_sid, "open", tel.open_streams);

    // 4. The batch decoder accepts a GOAWAY on stream 0 and refuses one on a stream.
    var good = bytes_with_cap(32);
    discard h2_encode_goaway(good, 1, H2_ERR_NO_ERROR);
    print("goaway_frame", match grpc_h2_wire_ready(good, 0, bytes_len(good), false) { Ok(b) => if b { 1 } else { 0 }, Err(_) => -1 });
    var bad = bytes_with_cap(32);
    discard h2_frame_encode_header(bad, 8, H2_GOAWAY, 0, 1);
    bytes_push_be(bad, 8, 0);
    print("goaway_on_stream", match grpc_h2_wire_ready(bad, 0, bytes_len(bad), false) { Ok(b) => if b { 1 } else { 0 }, Err(_) => -1 });
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/040-grpc-channel-pool-p2c-and-goaway.expected`
```
conns 4 max_streams 100 keepalive_ms 30000
first_pick 2 rng 1116302264
same_seed 2 rng 1116302264
draining_picks 0
none_healthy -1
backoff 50 290
frames 1 admitted 1
phase1 true wire 34 again false phase2 true wire2 17
goaway true last_peer_sid 1 open 1
goaway_frame 0
goaway_on_stream -1
```

## Why it is safe

- `grpc_pool_p2c_pick` reads the three slot vectors as `borrow Vec[Int]` and advances only its `var Int` generator, so the pool state is never modified by a pick.
- `main` declares no effect: every call in the program is pure, and no socket, clock or file is touched.
- The drain phase lives inside the connection, so a second `h2_conn_begin_drain_phase1` returns `false` instead of writing a second `GOAWAY` pair.
- The two `grpc_h2_wire_ready` answers are printed as `1`, `0` or `-1`, so a `Bool` and an error never meet in one `print`.

## Wrong attempt

The picker advances its generator, so the argument has to be a name made with `var`. The second generator is a `let`:

Wrong source: `examples/recipes/040-grpc-channel-pool-p2c-and-goaway.wrong.cm`
```
// Recipe 040: pick a pooled connection with Power-of-Two-Choices and drain a connection with the two-phase
// GOAWAY + PING handshake, both in memory. `grpc_pool_connect` is not called: it opens sockets and a TLS session.
import std.data;
import std.h2.frame;
import std.h2.hpack;
import std.h2_server.stream_io;
import std.h2_server.conn_driver;
import std.grpc_ipc.batch_wire;
import std.grpc_net.client_pool;

pub fn main() {
    // 1. The pool defaults.
    let cfg = grpc_pool_cfg_default("127.0.0.1", 443, H2TransportMode::TlsAlpnH2, 0);
    print("conns", cfg.conns_per_endpoint, "max_streams", cfg.max_streams_per_conn, "keepalive_ms", cfg.keepalive_ping_ms);

    // 2. Power-of-Two-Choices over four slots: slot 1 is draining, so it is never a candidate.
    let healthy = [1, 1, 1, 1];
    let draining = [0, 1, 0, 0];
    let active = [20, 0, 15, 2];
    var rng = 42;
    let first = grpc_pool_p2c_pick(healthy, draining, active, 100, rng);
    print("first_pick", first, "rng", rng);
    let rng2 = 42;
    let again = grpc_pool_p2c_pick(healthy, draining, active, 100, rng2);
    print("same_seed", again, "rng", rng2);
    var draining_picks = 0;
    var i = 0;
    while i < 64 {
        if grpc_pool_p2c_pick(healthy, draining, active, 100, rng) == 1 { draining_picks = draining_picks + 1; }
        i = i + 1;
    }
    print("draining_picks", draining_picks);
    print("none_healthy", grpc_pool_p2c_pick([0, 1], [0, 1], [0, 0], 100, rng));
    print("backoff", grpc_pool_backoff_ms(0, 99), grpc_pool_backoff_ms(3, 99));

    // 3. The server side of a drain: one open stream, then GOAWAY(2^31-1) + PING, then GOAWAY(last_peer_sid).
    let scfg = h2_server_cfg_default(H2TransportMode::CleartextTrustedMesh);
    var conn = match h2_conn_driver_new(scfg, 1000) { Ok(c) => c, Err(_) => { print("bad cfg"); return {}; } };
    var ns = vb_new(32);
    var vs = vb_new(32);
    discard vb_push(ns, bytes_from_str(":method"));
    discard vb_push(vs, bytes_from_str("POST"));
    discard vb_push(ns, bytes_from_str(":scheme"));
    discard vb_push(vs, bytes_from_str("https"));
    discard vb_push(ns, bytes_from_str(":path"));
    discard vb_push(vs, bytes_from_str("/echo.v1.EchoSvc/GetPing"));
    var enc = hpack_table_new(0, 8192);
    var hb = bytes_with_cap(64);
    discard hpack_encode_headers(enc, ns, vs, hb);
    var wire = bytes_with_cap(256);
    discard h2_encode_preface(wire);
    discard h2_encode_frame(wire, H2_HEADERS, H2_FLAG_END_HEADERS | H2_FLAG_END_STREAM, 1, hb);
    var pre = bytes_with_cap(64);
    var reqs = vb_new(32);
    let frames = match h2_conn_step_wire_chunk(conn, wire, 1000, pre, reqs) { Ok(n) => n, Err(_) => -1 };
    print("frames", frames, "admitted", vb_len(reqs));
    var ping = bytes_new(8);
    bytes_put_be(ping, 0, 8, 1);
    var out1 = bytes_with_cap(64);
    let p1 = h2_conn_begin_drain_phase1(conn, ping, out1);
    var out1b = bytes_with_cap(64);
    let p1b = h2_conn_begin_drain_phase1(conn, ping, out1b);
    var out2 = bytes_with_cap(64);
    let p2 = h2_conn_advance_drain_phase2(conn, ping, 1, out2);
    let tel = h2_conn_telemetry(conn);
    print("phase1", p1, "wire", bytes_len(out1), "again", p1b, "phase2", p2, "wire2", bytes_len(out2));
    print("goaway", tel.goaway_sent, "last_peer_sid", tel.last_peer_sid, "open", tel.open_streams);

    // 4. The batch decoder accepts a GOAWAY on stream 0 and refuses one on a stream.
    var good = bytes_with_cap(32);
    discard h2_encode_goaway(good, 1, H2_ERR_NO_ERROR);
    print("goaway_frame", match grpc_h2_wire_ready(good, 0, bytes_len(good), false) { Ok(b) => if b { 1 } else { 0 }, Err(_) => -1 });
    var bad = bytes_with_cap(32);
    discard h2_frame_encode_header(bad, 8, H2_GOAWAY, 0, 1);
    bytes_push_be(bad, 8, 0);
    print("goaway_on_stream", match grpc_h2_wire_ready(bad, 0, bytes_len(bad), false) { Ok(b) => if b { 1 } else { 0 }, Err(_) => -1 });
}
```

The compiler stops with the same message on both engines (the three warnings before it come from importing `std/grpc_net`):

Message: `examples/recipes/040-grpc-channel-pool-p2c-and-goaway.wrong.expected_err`
```
warning[W1504]: package `grpc_net` depends on 12 packages (fan-out limit 6)
warning[W1505]: package `std` has 743 top-level items (limit 400)
warning[W1503]: package `std` is depended on by 10 packages (fan-in limit 8)
error[E0112]: `grpc_pool_p2c_pick` changes its argument, but that name was made with `let`; only a `var` may be changed at line 24
help: make the name with `var` instead of `let`
```

## Fix

Make the second generator a `var`:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -20,7 +20,7 @@
     var rng = 42;
     let first = grpc_pool_p2c_pick(healthy, draining, active, 100, rng);
     print("first_pick", first, "rng", rng);
-    let rng2 = 42;
+    var rng2 = 42;
     let again = grpc_pool_p2c_pick(healthy, draining, active, 100, rng2);
     print("same_seed", again, "rng", rng2);
     var draining_picks = 0;
```

## See also

- [Str, Bytes and slices](../spec/LANGUAGE_GUIDE.md) (guide section 3)
- [Result, `?` and errors](../spec/LANGUAGE_GUIDE.md) (guide section 6)
- [Vectors, generics and maps](../spec/LANGUAGE_GUIDE.md) (guide section 8)
