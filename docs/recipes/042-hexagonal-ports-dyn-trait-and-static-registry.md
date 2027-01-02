# Swap a port adapter with dyn Trait and dispatch a fixed case with a registry

Status: current
Area: recipes
Covers: examples/recipes, tools/check_recipes.py
Tags: traits, dyn, registry, arena, resource
Goal: keep an application free of adapter code with a sealed trait, a dyn parameter and a static registry
Guide: 4, 7, 8
Wrong: examples/recipes/042-hexagonal-ports-dyn-trait-and-static-registry.wrong.cm

## Program

The port is a `sealed trait`; `Producer` and `Fetcher` are the only types that may implement it. `through(p: dyn Port, r: borrow Req)` is the application: it calls the port and never names an adapter, so the same call site serves both implementations and the choice stays with the caller.

The cases that never change go in a static `registry`: `R` maps integer keys to functions of one declared type, and `R.call(2, r)` answers `Option[Resp]`. The per-request scratch is a lexical `arena` block that returns a plain scalar, and the linear `Session` is bound with `with`, so it is closed on the normal exit and on a `?` early exit alike. No `@wire` annotation is involved: nothing here is a network or wire format.

Source: `examples/recipes/042-hexagonal-ports-dyn-trait-and-static-registry.cm`
```
// Recipe 042: hexagonal ports. A `sealed trait` is the port, two structs are the adapters, `dyn Port` is the swap at
// the call site, a static `registry` is the dispatch table for the cases that never change, an `arena` holds the
// per-request scratch, and `with` binds the linear session that owns the call.
struct Req { n: Int }
struct Resp { v: Int }

sealed trait Port {
    fn handle(borrow self, r: borrow Req): Resp;
}

struct Producer { bias: Int }
impl Port for Producer {
    fn handle(borrow self, r: borrow Req): Resp { Resp { v: r.n + self.bias } }
}

struct Fetcher { scale: Int }
impl Port for Fetcher {
    fn handle(borrow self, r: borrow Req): Resp { Resp { v: r.n * self.scale } }
}

// The application owns no adapter: it calls the port, and the caller chooses the implementation.
fn through(p: dyn Port, r: borrow Req): Int {
    let resp = p.handle(r);
    resp.v
}

// The two handlers of the static dispatch table.
fn produce(r: borrow Req): Resp { Resp { v: r.n + 1 } }
fn fetch(r: borrow Req): Resp { Resp { v: r.n * 10 } }

registry R: Registry[Int, fn(borrow Req): Resp] { 1 => produce, 2 => fetch };

enum PortErr { Closed }
impl Error for PortErr { code: "E_PORT", retryable: false, personal: false }

resource type Session closes PortErr {
    id: Int,
    on_unwind(self) { discard self.close(); }
}

fn open_session(id: Int): Result[PortErr, Session] {
    if id <= 0 { Err(PortErr::Closed) } else { Ok(Session { id: id }) }
}

fn run_in_session(id: Int, r: borrow Req): Result[PortErr, Int] {
    with s = open_session(id)? {
        Ok(s.id + through(Producer { bias: 1 }, r))
    }
}

pub fn main() {
    let r = Req { n: 4 };
    // The same call site, two adapters.
    print("dyn", through(Producer { bias: 1 }, r), through(Fetcher { scale: 10 }, r));
    // The static table: key 2 is `fetch`.
    match R.call(2, r) {
        Some(x) => print("registry", x.v),
        None => print("registry", 0),
    }
    // Per-request scratch lives in the arena; only the scalar leaves the block.
    let total = arena a {
        var buf = bytes_new_in(a, 8);
        bytes_put_be(buf, 0, 4, r.n);
        bytes_len(buf)
    };
    print("arena", total);
    print("with", run_in_session(7, r));
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/042-hexagonal-ports-dyn-trait-and-static-registry.expected`
```
dyn 5 40
registry 40
arena 8
with Ok(12)
```

## Why it is safe

- `Port` is sealed, so only the two adapters in this file can implement it and a `dyn Port` value can never come from outside.
- `through` takes the adapter by value and the request as `borrow Req`: the caller keeps the request and the adapter is consumed by the call.
- Every entry of `R` has the declared type `fn(borrow Req): Resp`, so `R.call` can only answer `Some(Resp)` or `None`.
- The arena block evaluates to `bytes_len(buf)`, an `Int`, so no region value escapes; `with` closes the session on both exits.

## Wrong attempt

An entry has to have the registry's function type. Here `fetch` answers an `Int`:

Wrong source: `examples/recipes/042-hexagonal-ports-dyn-trait-and-static-registry.wrong.cm`
```
// Recipe 042: hexagonal ports. A `sealed trait` is the port, two structs are the adapters, `dyn Port` is the swap at
// the call site, a static `registry` is the dispatch table for the cases that never change, an `arena` holds the
// per-request scratch, and `with` binds the linear session that owns the call.
struct Req { n: Int }
struct Resp { v: Int }

sealed trait Port {
    fn handle(borrow self, r: borrow Req): Resp;
}

struct Producer { bias: Int }
impl Port for Producer {
    fn handle(borrow self, r: borrow Req): Resp { Resp { v: r.n + self.bias } }
}

struct Fetcher { scale: Int }
impl Port for Fetcher {
    fn handle(borrow self, r: borrow Req): Resp { Resp { v: r.n * self.scale } }
}

// The application owns no adapter: it calls the port, and the caller chooses the implementation.
fn through(p: dyn Port, r: borrow Req): Int {
    let resp = p.handle(r);
    resp.v
}

// The two handlers of the static dispatch table.
fn produce(r: borrow Req): Resp { Resp { v: r.n + 1 } }
fn fetch(r: borrow Req): Int { r.n * 10 }

registry R: Registry[Int, fn(borrow Req): Resp] { 1 => produce, 2 => fetch };

enum PortErr { Closed }
impl Error for PortErr { code: "E_PORT", retryable: false, personal: false }

resource type Session closes PortErr {
    id: Int,
    on_unwind(self) { discard self.close(); }
}

fn open_session(id: Int): Result[PortErr, Session] {
    if id <= 0 { Err(PortErr::Closed) } else { Ok(Session { id: id }) }
}

fn run_in_session(id: Int, r: borrow Req): Result[PortErr, Int] {
    with s = open_session(id)? {
        Ok(s.id + through(Producer { bias: 1 }, r))
    }
}

pub fn main() {
    let r = Req { n: 4 };
    // The same call site, two adapters.
    print("dyn", through(Producer { bias: 1 }, r), through(Fetcher { scale: 10 }, r));
    // The static table: key 2 is `fetch`.
    match R.call(2, r) {
        Some(x) => print("registry", x.v),
        None => print("registry", 0),
    }
    // Per-request scratch lives in the arena; only the scalar leaves the block.
    let total = arena a {
        var buf = bytes_new_in(a, 8);
        bytes_put_be(buf, 0, 4, r.n);
        bytes_len(buf)
    };
    print("arena", total);
    print("with", run_in_session(7, r));
}
```

The compiler stops with the same message on both engines:

Message: `examples/recipes/042-hexagonal-ports-dyn-trait-and-static-registry.wrong.expected_err`
```
error[E0612]: registry `R`: `fetch` does not have the function type of the registry at line 31
```

## Fix

Give the entry the type the registry declares:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -26,7 +26,7 @@
 
 // The two handlers of the static dispatch table.
 fn produce(r: borrow Req): Resp { Resp { v: r.n + 1 } }
-fn fetch(r: borrow Req): Int { r.n * 10 }
+fn fetch(r: borrow Req): Resp { Resp { v: r.n * 10 } }
 
 registry R: Registry[Int, fn(borrow Req): Resp] { 1 => produce, 2 => fetch };
 
```

## See also

- [Structs, enums and `match`](../spec/LANGUAGE_GUIDE.md) (guide section 4)
- [Ownership: move, borrow, var, unique, freeing](../spec/LANGUAGE_GUIDE.md) (guide section 7)
- [Vectors, generics and maps](../spec/LANGUAGE_GUIDE.md) (guide section 8)
