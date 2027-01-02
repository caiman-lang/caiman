# Publish config with a watch and reuse handles with a LIFO pool

Status: current
Area: recipes
Covers: examples/recipes, tools/check_recipes.py

Tags: syncx, watch, rcu, pool, lease
Goal: publish a new config snapshot to readers and reuse a pooled handle instead of building a new one
Guide: 6, 7, 11
Wrong: examples/recipes/029-rcu-watch-config-and-lifo-pool.wrong.cm

## Program

`watch_new` pairs a publisher and a reader; `watch_publish` swaps in a new immutable snapshot and `watch_changed` suspends until a newer one exists. `pool_acquire` returns `PoolAcquire::Init(ticket)` on a cold pool and `PoolAcquire::Hit(lease)` when a handle is idle, and `lease_return` puts the handle back.

Source: `examples/recipes/029-rcu-watch-config-and-lifo-pool.cm`
```
// Recipe 029: publish a config snapshot with a `Watch` and reuse a handle with a LIFO `Pool`.
// A `Lease[T]` is linear: `lease_return` consumes it and hands the handle back to the pool.
import std.ctx.ctx;
import std.syncx.types;
import std.syncx.watch;
import std.syncx.pool;

fn checkout(ctx: borrow Context, p: borrow Pool[Int], init: Int): Result[SyncxErr, Lease[Int]] with Suspend, Clock {
    match pool_acquire(ctx, p)? {
        PoolAcquire::Init(ticket) => pool_init_commit(ticket, init),
        PoolAcquire::Hit(lease) => Ok(lease),
    }
}

fn demo(ctx: borrow Context): Result[SyncxErr, Unit] with Suspend, Clock {
    let (tx, rx) = watch_new(1);
    watch_publish(tx, 2);
    let seen = watch_changed(ctx, rx)?;
    let p = pool_new[Int](2, 0, false)?;
    let first = checkout(ctx, p, 40)?;
    let v = own(lease_get(first));
    lease_return(first);
    let second = checkout(ctx, p, 41)?;
    let w = own(lease_get(second));
    lease_return(second);
    print("config", seen, "first", v, "second", w);
    Ok({})
}

pub fn main() with Suspend, Clock {
    let ctx = ctx_background();
    match demo(ctx) {
        Ok(_) => print("done"),
        Err(e) => print("err", e),
    }
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/029-rcu-watch-config-and-lifo-pool.expected`
```
config 2 first 40 second 40
done
```

## Why it is safe

- `watch_changed` and `pool_acquire` take the `Context` by borrow, so `ctx` stays usable for the whole of `demo`.
- A `Lease[T]` is linear: `lease_get` only borrows the pooled handle and `lease_return` consumes the lease.
- The second `checkout` prints `40`, not `41`: the pool handed back the same handle, so no second one was built.

## Wrong attempt

Reading the lease after `lease_return` uses a linear handle that was already moved:

Wrong source: `examples/recipes/029-rcu-watch-config-and-lifo-pool.wrong.cm`
```
// Recipe 029: publish a config snapshot with a `Watch` and reuse a handle with a LIFO `Pool`.
// A `Lease[T]` is linear: `lease_return` consumes it and hands the handle back to the pool.
import std.ctx.ctx;
import std.syncx.types;
import std.syncx.watch;
import std.syncx.pool;

fn checkout(ctx: borrow Context, p: borrow Pool[Int], init: Int): Result[SyncxErr, Lease[Int]] with Suspend, Clock {
    match pool_acquire(ctx, p)? {
        PoolAcquire::Init(ticket) => pool_init_commit(ticket, init),
        PoolAcquire::Hit(lease) => Ok(lease),
    }
}

fn demo(ctx: borrow Context): Result[SyncxErr, Unit] with Suspend, Clock {
    let (tx, rx) = watch_new(1);
    watch_publish(tx, 2);
    let seen = watch_changed(ctx, rx)?;
    let p = pool_new[Int](2, 0, false)?;
    let first = checkout(ctx, p, 40)?;
    let v = own(lease_get(first));
    lease_return(first);
    let again = own(lease_get(first));
    let second = checkout(ctx, p, 41)?;
    let w = own(lease_get(second));
    lease_return(second);
    print("config", seen, "first", v, "again", again, "second", w);
    Ok({})
}

pub fn main() with Suspend, Clock {
    let ctx = ctx_background();
    match demo(ctx) {
        Ok(_) => print("done"),
        Err(e) => print("err", e),
    }
}
```

The compiler stops with the same message on both engines:

Message: `examples/recipes/029-rcu-watch-config-and-lifo-pool.wrong.expected_err`
```
error[E0107]: resource `first` is used after it was closed or moved (moved at line 22) at line 23
help: or bind it in a `with` scope (`with r = ... { ... }`)
```

## Fix

Read the handle before returning the lease:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -20,11 +20,10 @@
     let first = checkout(ctx, p, 40)?;
     let v = own(lease_get(first));
     lease_return(first);
-    let again = own(lease_get(first));
     let second = checkout(ctx, p, 41)?;
     let w = own(lease_get(second));
     lease_return(second);
-    print("config", seen, "first", v, "again", again, "second", w);
+    print("config", seen, "first", v, "second", w);
     Ok({})
 }
 
```

## See also

- [Result, `?` and errors](../spec/LANGUAGE_GUIDE.md) (guide section 6)
- [Ownership: move, borrow, var, unique, freeing](../spec/LANGUAGE_GUIDE.md) (guide section 7)
- [Channels, producer/consumer, cancellation](../spec/LANGUAGE_GUIDE.md) (guide section 11)
- [Common compile errors](../spec/LANGUAGE_GUIDE.md) (guide section 17)
