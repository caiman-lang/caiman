# Scopes, pooled values and shared initialization

Status: current
Area: stdlib
Covers: std/wire/scope.cm, std/wire/pool.cm, std/wire/once_cell.cm, prototype/src/wirelower.rs

2027-01-01. Supersedes nothing.

A scope remembers what it opened so it can close those values in reverse order.

The layer 2 package `wire` depends only on `std`. Import the modules you use and
list `wire` in the consuming package's dependencies. The examples use explicit
type arguments to select concrete implementations.

## Request and application scopes

```caiman
import std.wire.scope;

pub fn main() {
    var m = scope_mask_new();
    discard scope_mark(m, 3);
    discard scope_mark(m, 9);
    print(scope_pop(m), scope_pop(m), scope_pop(m));
}
```

A `ScopeMask64` records successful opens by dependency rank from 0 through 63.
`scope_pop` clears the highest remaining rank. The example prints `9 3 -1`.
Use `app_stack_new()` for lazily initialized values that can finish out of
order. Its `AppInitStack` stores the actual order of `app_push` calls, with
room for 64 slots allocated once at creation. `app_pop` returns the last one
pushed. Both pop operations return `-1` when empty. Both insertion operations
return `false` for an invalid or already active slot. A popped slot can be
opened again.

## Bounded pools

`std.wire.pool` provides `pool_new[T](capacity, make_item, reset)`. It fills
a bounded channel by calling `make_item` with each index starting at zero.
The capacity must be in 1 through 65536. `pool_acquire[T](pool, deadline_ms)`
takes an idle item immediately or waits up to the supplied number of
milliseconds. A nonpositive timeout only permits an immediate acquisition.
Exhaustion returns `PoolErr::AcquireTimeout`.

A successful acquisition returns a linear `Lease[T]`. Use `lease_borrow[T]`
to read the value. Return the lease with `lease_close[T]`, which consumes it,
applies the non-suspending `reset` function and returns its result to the
channel. Cancellation uses the same function from `on_unwind`. Calling
`lease.close()` also runs the specialized reset and return operation.
After all borrowers finish, consume the pool with `pool_close[T]`.
A lease left open on a normal path is an error (`E0107`).

## Shared initialization

`std.wire.once_cell` provides `once_new[E, T]()` and `once_share[E, T](cell)`.
Pass the resulting `OnceRef[E, T]` to riverflows on the same shard.
`once_get[E, T](reader, provider)` elects a single caller to run a suspending
provider returning `Result[E, T]`. Other callers wait for its result.
A success is cached. An error goes only to callers already queued for
that attempt, and the next attempt can retry. If the leader is cancelled,
its unwind hook passes a retry signal to the waiters. The first waiter
to acquire the token starts the next attempt.

This implementation uses a channel token and one shared reply channel per
attempt. Each waiter forwards the answer to the next. The value and error must be
safe to share by copy. Reads of an initialized cell still use the channel.
Cross-shard atomic publication and the six-instruction read target remain
unverified.

## Provider declarations

A provider is a function with a `@wire` attribute. Its result type identifies
the dependency, and its parameters identify the values it needs. The
`lifetime` argument accepts `"app"`, `"scoped"`, `"pooled"` and `"transient"`.
A `@wire_root` signature lists the available providers. A `@wire_test`
signature names the base root and replacements. `Lazy[E, T]` identifies a
slot by number. Lazy edges participate in cycle and lifetime checking.

```caiman
@wire(lifetime: "app")
fn answer(): Int { 42 }

@wire_root(providers: [answer])
fn start(): Int;
```

Define the root in the application package. A missing provider is `E0601`,
a duplicate is `E1402`, and a cycle is `E1503`. A value kept for the whole
application cannot capture a scoped or pooled dependency, including through
a transient or lazy edge (`E0202`).

## Composition roots

A provider builds a value. The compiler connects its parameters to the
providers of those types. A root input can supply a dependency directly.

```caiman
struct Config { base: Int }
struct Index { first: Int }

@wire(lifetime: "app")
fn index(cfg: Config): Index { Index { first: cfg.base + 1 } }

@wire(lifetime: "transient")
fn answer(x: Index): Int { x.first + 1 }

@wire_root(providers: [answer, index])
fn run(cfg: Config): Int;

fn main() { print(run(Config { base: 40 })); }
```

The example prints 42. A provider that can fail returns `Result[E, T]`.
A failed constructor closes completed resources in reverse order and
returns the original error, converting it when the root uses another
error type. Duplicate providers and missing inputs fail during compilation.
Cycles include lazy dependencies. Application providers cannot capture
request resources through a transient helper.

A root that returns `AppScope` stores application values for reuse. For
each request entry point the compiler generates a function named after
the root and provider, separated by an underscore. For example, a root
named `start` and a handler named `serve` produce `start_serve(app)` when
there are no root inputs. With inputs, pass them after the application.
Check authorization before invoking that function. Each invocation
constructs the required scoped and pooled dependencies, then closes
the resources it still owns in reverse order. A resource-owning application
uses `Result[E, AppScope]` and the caller closes it with `app.close()`.

Use `bind: Port` on a provider of a concrete implementation and accept
`borrow dyn Port` in the handler. A declaration such as
`@wire_test(base: start, replace: [Port => simulated])` uses the replacement
provider and omits its predecessor's unused dependencies. Bind the result
to a local with an inferred type because its physical fields may differ.
Inspect the selected dependencies with `--emit-contexts --json` or `--audit`.

Request entry points construct their dependencies when called. A field
whose first use depends on a later branch still needs explicit control
flow. Use `once_get` for deferred application initialization.
