# Wait on several channels and a timeout with select

Status: current
Area: recipes
Covers: examples/recipes, tools/check_recipes.py

Tags: select, channels, timeout, ctx, concurrency
Goal: wait for whichever of a receive, a send, a context cancel or a timeout is ready first
Guide: 9, 11
Wrong: examples/recipes/027-typed-select-channels-and-timeout.wrong.cm

## Program

A `select` holds one arm per event: `v <- recv(ch)`, `send(ch, v)`, `e <- ctx_done(ctx)`, `after ms` or `default`. Each arm body is an expression of the same type, so the whole `select` is one value. `default` never suspends, so it cannot be combined with `after`.

Source: `examples/recipes/027-typed-select-channels-and-timeout.cm`
```
// Recipe 027: a typed `select` over a receive, a send, `ctx_done`, `after` and `default`.
// Every arm body is an expression of the same type, so the whole `select` is one value.
import std.ctx.ctx;

pub fn main() with Suspend, Clock {
    let ctx = ctx_background();
    let (tx, rx) = channel(2, Block);
    let (tx2, rx2) = channel(1, Block);

    // 1. the receive arm is the ready one: a value is already queued.
    discard send(tx, 7);
    let got = select {
        v <- recv(rx) => v,
        _e <- ctx_done(ctx) => -1,
        after 5000 => -2,
    };

    // 2. the send arm is the ready one: `tx2` has room.
    let sent = select {
        send(tx2, 9) => recv(rx2),
        after 5000 => -2,
    };

    // 3. nothing is ready, so `default` wins without suspending.
    let idle = select {
        v <- recv(rx) => v,
        default => -3,
    };

    print("got", got, "sent", sent, "idle", idle);
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/027-typed-select-channels-and-timeout.expected`
```
got 7 sent 9 idle -3
```

## Why it is safe

- Every arm body is an `Int`, so `got`, `sent` and `idle` have one static type whatever arm wins.
- `ctx_done` needs the `Clock` effect, which `main` declares, and `default` makes the third `select` non-suspending.
- The first two `select`s each have exactly one ready arm, so the printed values do not depend on scheduling.

## Wrong attempt

Writing two `default` arms in one `select`; the compiler allows at most one `default`, one `after` and one `ctx_done` arm per `select`:

Wrong source: `examples/recipes/027-typed-select-channels-and-timeout.wrong.cm`
```
// Recipe 027: a typed `select` over a receive, a send, `ctx_done`, `after` and `default`.
// Every arm body is an expression of the same type, so the whole `select` is one value.
import std.ctx.ctx;

pub fn main() with Suspend, Clock {
    let ctx = ctx_background();
    let (tx, rx) = channel(2, Block);
    let (tx2, rx2) = channel(1, Block);

    // 1. the receive arm is the ready one: a value is already queued.
    discard send(tx, 7);
    let got = select {
        v <- recv(rx) => v,
        _e <- ctx_done(ctx) => -1,
        after 5000 => -2,
    };

    // 2. the send arm is the ready one: `tx2` has room.
    let sent = select {
        send(tx2, 9) => recv(rx2),
        after 5000 => -2,
    };

    // 3. nothing is ready, so `default` wins without suspending.
    let idle = select {
        v <- recv(rx) => v,
        default => -3,
        default => -4,
    };

    print("got", got, "sent", sent, "idle", idle);
}
```

The compiler stops with the same message on both engines:

Message: `examples/recipes/027-typed-select-channels-and-timeout.wrong.expected_err`
```
error[E1401]: `select` may have at most one `default` arm at line 28
```

## Fix

Keep one `default` arm:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -25,7 +25,6 @@
     let idle = select {
         v <- recv(rx) => v,
         default => -3,
-        default => -4,
     };
 
     print("got", got, "sent", sent, "idle", idle);
```

## See also

- [Effects](../spec/LANGUAGE_GUIDE.md) (guide section 9)
- [Channels, producer/consumer, cancellation](../spec/LANGUAGE_GUIDE.md) (guide section 11)
- [Common compile errors](../spec/LANGUAGE_GUIDE.md) (guide section 17)
