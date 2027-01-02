# Bound work with a ctx deadline and carry a traceparent

Status: current
Area: recipes
Covers: examples/recipes, tools/check_recipes.py

Tags: ctx, deadline, cancel, traceparent, resource
Goal: give a block a deadline and a cancel scope, and parse and re-format a W3C traceparent
Guide: 6, 7, 9
Wrong: examples/recipes/026-context-deadlines-and-traceparent.wrong.cm

## Program

`ctx_timeout` and `ctx_with_cancel` return linear `resource type` scopes, and `with s = ... { ... }` closes them on every exit, including a `?` early return. `ctx_parse_headers` reads a raw `traceparent` header into a `Context`, and `ctx_format_traceparent` writes it back out.

Source: `examples/recipes/026-context-deadlines-and-traceparent.cm`
```
// Recipe 026: a deadline scope and a cancel scope from `std/ctx`, plus a W3C traceparent round trip.
// Both scopes are linear `resource type`s, so `with` closes them on every exit path.
import std.ctx.ctx;

fn bounded(): Result[CtxErr, Bool] with Clock {
    with s = ctx_timeout(ctx_background(), 5000)? {
        ctx_check(scope_ctx(s))?;
        Ok(ctx_deadline_ns(scope_ctx(s)) > 0)
    }
}

fn canceled(): Result[CtxErr, Bool] with Clock {
    with s = ctx_with_cancel(ctx_background())? {
        let before = ctx_is_done(cancel_scope_ctx(s));
        cancel_scope_trigger(s);
        Ok(before == false && ctx_is_done(cancel_scope_ctx(s)))
    }
}

pub fn main() with Clock {
    let bg = ctx_background();
    let raw = bytes_from_str("00-ffffffffffffffffffffffffffffffff-8000000000000001-ff");
    let c = ctx_parse_headers(bg, raw, bytes_new(0), 0);
    var out = bytes_with_cap(64);
    let ok = ctx_format_traceparent(c, out);
    match str_from_bytes(out) {
        Ok(tp) => print("traceparent", ok, tp),
        Err(_) => print("traceparent", false, "none"),
    }
    match bounded() {
        Ok(b) => print("bounded", b),
        Err(e) => print("ctx err", e),
    }
    match canceled() {
        Ok(b) => print("canceled", b),
        Err(e) => print("ctx err", e),
    }
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/026-context-deadlines-and-traceparent.expected`
```
traceparent true 00-ffffffffffffffffffffffffffffffff-8000000000000001-ff
bounded true
canceled true
```

## Why it is safe

- `DeadlineScope` and `CancelScope` are linear, so `with` closes them on the normal exit and on the `?` exit of `ctx_check(scope_ctx(s))?`.
- `ctx_check` and `ctx_deadline_ns` read the scope's `Context` by borrow, so the scope is not consumed by the check.
- `ctx_format_traceparent` writes into `out`, a `var Bytes` the caller owns, and returns `Bool` when the trace ids are missing.

## Wrong attempt

Binding the scope with `let` and never closing it leaves a linear resource open at the exit:

Wrong source: `examples/recipes/026-context-deadlines-and-traceparent.wrong.cm`
```
// Recipe 026: a deadline scope and a cancel scope from `std/ctx`, plus a W3C traceparent round trip.
// Both scopes are linear `resource type`s, so `with` closes them on every exit path.
import std.ctx.ctx;

fn bounded(): Result[CtxErr, Bool] with Clock {
    let s = ctx_timeout(ctx_background(), 5000)?;
    ctx_check(scope_ctx(s))?;
    Ok(ctx_deadline_ns(scope_ctx(s)) > 0)
}

fn canceled(): Result[CtxErr, Bool] with Clock {
    with s = ctx_with_cancel(ctx_background())? {
        let before = ctx_is_done(cancel_scope_ctx(s));
        cancel_scope_trigger(s);
        Ok(before == false && ctx_is_done(cancel_scope_ctx(s)))
    }
}

pub fn main() with Clock {
    let bg = ctx_background();
    let raw = bytes_from_str("00-ffffffffffffffffffffffffffffffff-8000000000000001-ff");
    let c = ctx_parse_headers(bg, raw, bytes_new(0), 0);
    var out = bytes_with_cap(64);
    let ok = ctx_format_traceparent(c, out);
    match str_from_bytes(out) {
        Ok(tp) => print("traceparent", ok, tp),
        Err(_) => print("traceparent", false, "none"),
    }
    match bounded() {
        Ok(b) => print("bounded", b),
        Err(e) => print("ctx err", e),
    }
    match canceled() {
        Ok(b) => print("canceled", b),
        Err(e) => print("ctx err", e),
    }
}
```

The compiler stops with the same message on both engines:

Message: `examples/recipes/026-context-deadlines-and-traceparent.wrong.expected_err`
```
error[E0107]: resource `s` (declared at line 6) is not closed before this exit at line 7
help: call `s.close()` before this exit, or move it; or bind it in a `with` scope (`with r = ... { ... }`)
```

## Fix

Bind the scope with `with` so the compiler closes it on every exit path:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -3,9 +3,10 @@
 import std.ctx.ctx;
 
 fn bounded(): Result[CtxErr, Bool] with Clock {
-    let s = ctx_timeout(ctx_background(), 5000)?;
-    ctx_check(scope_ctx(s))?;
-    Ok(ctx_deadline_ns(scope_ctx(s)) > 0)
+    with s = ctx_timeout(ctx_background(), 5000)? {
+        ctx_check(scope_ctx(s))?;
+        Ok(ctx_deadline_ns(scope_ctx(s)) > 0)
+    }
 }
 
 fn canceled(): Result[CtxErr, Bool] with Clock {
```

## See also

- [Result, `?` and errors](../spec/LANGUAGE_GUIDE.md) (guide section 6)
- [Ownership: move, borrow, var, unique, freeing](../spec/LANGUAGE_GUIDE.md) (guide section 7)
- [Effects](../spec/LANGUAGE_GUIDE.md) (guide section 9)
- [Common compile errors](../spec/LANGUAGE_GUIDE.md) (guide section 17)
