# Run a request through the five-phase middleware firewall and shed overload with a 503

Status: current
Area: recipes
Covers: examples/recipes, std/middleware/types.cm, std/middleware/phase5_outbound.cm, std/resilience/bulkhead.cm, std/text.cm, tools/check_recipes.py

Tags: middleware, bulkhead, shedding, headers, opaque
Goal: seal one response through the pure middleware firewall, apply the Phase 5 security headers, and shed the next request with a pre-baked 503 while the edge bulkhead is full
Guide: 6, 7, 9, 11, 17
Wrong: examples/recipes/032-five-phase-middleware-and-overload-shedding.wrong.cm

## Program

Implement `PureMwStep` on a small struct, build `SimAppDeps` over a one-slot bulkhead, and run `mw_firewall_execute_pure`: the step marks the scope sensitive, builds an OK response and applies `mw_apply_outbound_headers`. Then hold the only bulkhead slot and run a second request, which is shed with 503, gRPC 14 and `Retry-After: 1`.

Measured with `CAIMAN_STATS=1` on the C engine at commit 74fc2032, the program takes 23 block allocations (`alloc_block`) as written versus 23 with one more shed pass through `mw_firewall_execute_pure`, and that extra pass costs one call frame (`alloc_frame` 13 to 14) and no block or bytes allocation; the interpreter prints no stats (unverified there).

Source: `examples/recipes/032-five-phase-middleware-and-overload-shedding.cm`
```
// Recipe 032: run one request through the five-phase middleware firewall (`mw_firewall_execute_pure`), which seals
// the only `SafeWireResponse` witness, and shed the next request with a pre-baked 503 while the edge bulkhead is
// full. The step marks the scope sensitive and applies the Phase 5 security headers itself.
import std.ctx.ctx;
import std.resilience.bulkhead;
import std.err.err;
import std.middleware.types;
import std.middleware.phase5_outbound;
import std.text;

struct EchoStep { body: Str }

impl PureMwStep for EchoStep {
    fn step_pure(
        borrow self, sim: borrow SimAppDeps, ctx: borrow Context,
        scope: var ReqScope, cb: var CauseBuf, req: var WireRequest
    ): Result[AppError, WireResponse] with Clock, Suspend {
        let _ = sim.firewall_epoch;
        let _ = ctx_is_done(ctx);
        let _ = cause_buf_allocated_bytes(cb);
        let _ = bytes_len(req.body);
        mw_scope_mark_sensitive(scope);
        var resp = mw_resp_ok(200, "application/json", bytes_from_str(self.body));
        mw_apply_outbound_headers(scope, resp);
        Ok(resp)
    }
}

pub fn main() with Clock, Suspend {
    let cfg = BulkheadConfig { max_concurrent: 1, queue_capacity: 0, policy: BulkheadQueuePolicy::FailImmediate, retry_after_ms: 1000 };
    let bh = match bulkhead_new(cfg) { Ok(b) => b, Err(_) => { return {}; } };
    let sim = mw_sim_deps_new(bh, 2000, 7, 1);
    let step = EchoStep { body: "{\"ok\":true}" };

    // A free slot: the step runs and the firewall seals the response.
    var req = mw_req_new(ProtocolKind::Http1, 1, 1, "/v1/orders", bytes_new(0));
    let ok = mw_firewall_execute_pure(sim, ctx_background(), req, step);
    print("ok", mw_safe_http_status(ok), "epoch", mw_safe_epoch(ok), "flags", mw_safe_flags(ok));
    // The header block is CRLF-terminated; drop the CR bytes so the printed lines end in LF only.
    match str_from_bytes(text_replace_all(mw_safe_headers_copy(ok), bytes_from_str("\r"), bytes_new(0))) { Ok(s) => print(s), Err(_) => print("bad headers") }

    // Hold the only slot: the next request never reaches the step and is shed with a static 503.
    let held = match bulkhead_try_acquire(sim.edge_bulkhead) { Ok(p) => p, Err(_) => { return {}; } };
    var req2 = mw_req_new(ProtocolKind::Http1, 1, 1, "/v1/orders", bytes_new(0));
    let shed = mw_firewall_execute_pure(sim, ctx_background(), req2, step);
    print("shed", mw_safe_http_status(shed), "grpc", mw_safe_grpc_status(shed), "retry_after", mw_safe_retry_after(shed), "total", mw_sim_shed_total(sim));
    match str_from_bytes(mw_safe_body_copy(shed)) { Ok(s) => print(s), Err(_) => print("bad body") }
    discard bulkhead_release(sim.edge_bulkhead, held);
}
```

Run with `$CAIMAN_PROTO` on both engines:

Output: `examples/recipes/032-five-phase-middleware-and-overload-shedding.expected`
```
ok 200 epoch 7 flags 5
Content-Type: application/json
Cache-Control: no-store
Pragma: no-cache
Vary: Authorization
Strict-Transport-Security: max-age=63072000; includeSubDomains
X-Content-Type-Options: nosniff
X-Frame-Options: DENY

shed 503 grpc 14 retry_after 1 total 1
{"type":"urn:caiman:problem:unavailable","title":"Service Unavailable","status":503,"detail":"Service temporarily overloaded.","code":"OVERLOADED","retryable":true,"retry_after_sec":1}
```

## Why it is safe

- `SafeWireResponse` and `ReqScope` are opaque outside `std/middleware`: the only way to a sealed response is `mw_firewall_execute_pure`, and a step reads the scope only through `mw_scope_*`.
- The edge bulkhead is checked before the request arena exists, so an overloaded edge answers the static 503 without allocating or running the step.
- `mw_apply_outbound_headers` strips and re-adds the security headers on the way out, so a sensitive scope always carries `no-store`, HSTS, `nosniff` and `X-Frame-Options`.
- `main` declares `with Clock, Suspend` because the firewall opens a deadline scope and moves values over channels; nothing it prints comes from the clock.

## Wrong attempt

Building the `SafeWireResponse` witness by hand, to answer without running the firewall, is rejected: the type is opaque outside package `middleware`.

Wrong source: `examples/recipes/032-five-phase-middleware-and-overload-shedding.wrong.cm`
```
// Recipe 032: run one request through the five-phase middleware firewall (`mw_firewall_execute_pure`), which seals
// the only `SafeWireResponse` witness, and shed the next request with a pre-baked 503 while the edge bulkhead is
// full. The step marks the scope sensitive and applies the Phase 5 security headers itself.
import std.ctx.ctx;
import std.resilience.bulkhead;
import std.err.err;
import std.middleware.types;
import std.middleware.phase5_outbound;
import std.text;

struct EchoStep { body: Str }

impl PureMwStep for EchoStep {
    fn step_pure(
        borrow self, sim: borrow SimAppDeps, ctx: borrow Context,
        scope: var ReqScope, cb: var CauseBuf, req: var WireRequest
    ): Result[AppError, WireResponse] with Clock, Suspend {
        let _ = sim.firewall_epoch;
        let _ = ctx_is_done(ctx);
        let _ = cause_buf_allocated_bytes(cb);
        let _ = bytes_len(req.body);
        mw_scope_mark_sensitive(scope);
        var resp = mw_resp_ok(200, "application/json", bytes_from_str(self.body));
        mw_apply_outbound_headers(scope, resp);
        Ok(resp)
    }
}

pub fn main() with Clock, Suspend {
    let cfg = BulkheadConfig { max_concurrent: 1, queue_capacity: 0, policy: BulkheadQueuePolicy::FailImmediate, retry_after_ms: 1000 };
    let bh = match bulkhead_new(cfg) { Ok(b) => b, Err(_) => { return {}; } };
    let sim = mw_sim_deps_new(bh, 2000, 7, 1);
    let step = EchoStep { body: "{\"ok\":true}" };

    // A free slot: the step runs and the firewall seals the response.
    var req = mw_req_new(ProtocolKind::Http1, 1, 1, "/v1/orders", bytes_new(0));
    let ok = SafeWireResponse { inner: mw_resp_ok(200, "application/json", bytes_from_str("{\"ok\":true}")), firewall_epoch: 7, trace_id_hex: "" };
    print("ok", mw_safe_http_status(ok), "epoch", mw_safe_epoch(ok), "flags", mw_safe_flags(ok));
    // The header block is CRLF-terminated; drop the CR bytes so the printed lines end in LF only.
    match str_from_bytes(text_replace_all(mw_safe_headers_copy(ok), bytes_from_str("\r"), bytes_new(0))) { Ok(s) => print(s), Err(_) => print("bad headers") }

    // Hold the only slot: the next request never reaches the step and is shed with a static 503.
    let held = match bulkhead_try_acquire(sim.edge_bulkhead) { Ok(p) => p, Err(_) => { return {}; } };
    var req2 = mw_req_new(ProtocolKind::Http1, 1, 1, "/v1/orders", bytes_new(0));
    let shed = mw_firewall_execute_pure(sim, ctx_background(), req2, step);
    print("shed", mw_safe_http_status(shed), "grpc", mw_safe_grpc_status(shed), "retry_after", mw_safe_retry_after(shed), "total", mw_sim_shed_total(sim));
    match str_from_bytes(mw_safe_body_copy(shed)) { Ok(s) => print(s), Err(_) => print("bad body") }
    discard bulkhead_release(sim.edge_bulkhead, held);
}
```

The compiler prints the same message on both engines:

Message: `examples/recipes/032-five-phase-middleware-and-overload-shedding.wrong.expected_err`
```
warning[W1504]: package `middleware` depends on 16 packages (fan-out limit 6)
warning[W1505]: package `std` has 539 top-level items (limit 400)
warning[W1503]: package `std` is depended on by 18 packages (fan-in limit 8)
error[E0706]: `SafeWireResponse` is opaque outside package `middleware`: a literal in package `main`; only a function that `middleware` exposes may build or open it at line 37 of <root>/examples/recipes/032-five-phase-middleware-and-overload-shedding.wrong.cm
help: use public accessors: `mw_safe_http_status(r)`, `mw_safe_status(r)`, `mw_safe_grpc_status(r)`, `mw_safe_retry_after(r)`, `mw_safe_flags(r)`, `mw_safe_epoch(r)`, `mw_safe_trace_id(r)`, `mw_safe_grpc_message(r)`, `mw_safe_headers_copy(r)`, `mw_safe_body_copy(r)`, `_mw_static_503_shed(proto, epoch)`, `mw_firewall_execute_pure(sim, conn_ctx, req, step)`
```

## Fix

Obtain the witness from `mw_firewall_execute_pure`; the `mw_safe_*` accessors read it.

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -34,7 +34,7 @@
 
     // A free slot: the step runs and the firewall seals the response.
     var req = mw_req_new(ProtocolKind::Http1, 1, 1, "/v1/orders", bytes_new(0));
-    let ok = SafeWireResponse { inner: mw_resp_ok(200, "application/json", bytes_from_str("{\"ok\":true}")), firewall_epoch: 7, trace_id_hex: "" };
+    let ok = mw_firewall_execute_pure(sim, ctx_background(), req, step);
     print("ok", mw_safe_http_status(ok), "epoch", mw_safe_epoch(ok), "flags", mw_safe_flags(ok));
     // The header block is CRLF-terminated; drop the CR bytes so the printed lines end in LF only.
     match str_from_bytes(text_replace_all(mw_safe_headers_copy(ok), bytes_from_str("\r"), bytes_new(0))) { Ok(s) => print(s), Err(_) => print("bad headers") }
```

## See also

- [Result, `?` and errors](../spec/LANGUAGE_GUIDE.md) (guide section 6)
- [Ownership: move, borrow, var, unique, freeing](../spec/LANGUAGE_GUIDE.md) (guide section 7)
- [Effects](../spec/LANGUAGE_GUIDE.md) (guide section 9)
- [Channels, producer/consumer, cancellation](../spec/LANGUAGE_GUIDE.md) (guide section 11)
- [Common compile errors](../spec/LANGUAGE_GUIDE.md) (guide section 17)
