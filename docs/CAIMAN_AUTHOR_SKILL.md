# Caiman Authoring Skill (AI Agents & External Developers)

Status: current
Area: guide
Covers: docs/spec/LANGUAGE_GUIDE.md, docs/spec/ERROR_CODES.md, tools/check_recipes.py

Run `caiman doctor` to check the toolchain. Before writing a `.cm` file, find a working example with `caiman recipe search <query>` and `caiman recipe show 005`. Compare the wrong attempt with the fix. Use `caiman search <name>` for signatures and `caiman explain E0118` for diagnostics.

## 1. Layer 0-3 vs Layer 4 Split

- **Layer 0-3 (Plain, value-like — never move, copy freely):** `Int` (64-bit), `Float` (64-bit), `UInt8`..`UInt64`, `Int8`..`Int64`, `Bool`, `Str`, plain `struct`, plain `enum`, and `Option[T]` / `Result[E, T]` with plain payloads. Passing or returning these never moves or invalidates a binding.
- **Layer 4 (Owned / linear / scoped):** `Bytes`, `Vec[T]`, `unique type`, `resource type`, foreign handles, `arena` regions (`T@a`), and any `struct`/`enum`/`Option`/`Result` holding one. Only Layer 4 types follow ownership, mode, and region rules.

**Syntax quick-check.** Avoid `0xFF` hex literals, `/* */` comments, bare `return;` in `Unit` fns, `if let`/`while let`/`let ... else`, or `Int`+`Float`/`UInt8` mixing (`widen`, `cv_to_u8`, `float`, `to_int`). `Str` has only `+` and `len(s)` (UTF-8 bytes; use `Bytes` for slicing). Keep `std.*` imports lean (`warning[W1505]` > 400 `std` items).

## 2. Top 10 Rust / Go / TS Habits That Fail in Caiman

| # | Habit & Code | Why It Fails | Idiomatic Caiman Fix |
|---|---|---|---|
| 1 | `E0118` Call-scoped alias (`write_at(b, read_len(b))`) | Mutating/moving arg and another arg (or `==` sides) lend the same root in one call | Bind first: `let n = read_len(b); write_at(b, n);` |
| 2 | `E0119` Temporary across `Suspend` (`f(bytes_new(4), recv(ch))`) | Owned `Bytes`/unique temporary live across a suspending operand/condition | Bind the buffer or suspending result with `let` before the call |
| 3 | `E0102`/`E0113` Parameter modes & `// modes: new` | Default: unmarked `Bytes` **moves** (`E0102`); `bytes_set` needs `var` (`E0113`) | Default: `borrow Bytes` (read), `var Bytes` (mutate caller `var`), `unique Bytes` (move+return). With `// modes: new`: unmarked reads, `var x: T` mutates, `own x: T` moves |
| 4 | `E0103`-`E0105` Second-class borrows | Storing `borrow` in `struct`/`Option`/channel, spawning it, or returning without source | Return owned value or `borrow[p] T`; never store `borrow` in types (`E0105`) |
| 5 | `E0107`/`E0805` Linear `resource type` | Missing `on_unwind(self)` (`E0805`), `?` while resource open, or leaked path (`E0107`) | Declare `on_unwind(self) { ... }` (add `deadline` if suspending); use `with r = open()? { ... }` or `discard r.close();` on every path |
| 6 | `E0201`-`E0203` `arena` & `@region` escape | Returning `T@a`, storing `T@a` in outer `var`/`Vec`, or naming `@a` in signatures | Allocate via `bytes_new_in(a, n)` / `T.new_in(a, ...)` inside `arena a budget N { ... }`, pass as `borrow`/`var`, return scalars |
| 7 | `E0706` `opaque` witness forgery | `T { ... }`, field read, or destructuring on a manifest `opaque` type outside its package | Call exposed constructors/readers (e.g. `std.acl`: `acl_tab_find`, `acl_authorize`) |
| 8 | `E0501`/`E1414` `Result[E, T]` & `is` | `Result[Ok, Err]` is backwards (`E` is FIRST, needs `impl Error`); `if let` is invalid | Put `Result[MyErr, Val]`, `impl Error for MyErr { code: "...", retryable: false, personal: false }`; use `x is Ok(v)` / `x is not Err(_)` |
| 9 | `E0301` Undeclared effects | `pub fn` or `exposes` fn omits `with Disk, Net, Clock, Rand, Spawn, Suspend, Foreign[X]` | Private `fn` infers effects; `pub fn` declares all effects (including non-`Suspend` effects of `spawn f()`) |
| 10 | `W/E1601`-`E1605` Size caps in packages | Package `caiman.toml` caps: `<= 60` code lines/fn, nesting `<= 4`, params `<= 6`, file `<= 500` | Split helpers early; only suppress with `// allow: <rule> reason="..."` |

## 3. Verified Patterns & Anti-Patterns

Call-scoped alias trap (`E0118`) — bind the read into a `let` before mutating the same root:

```cm
// expect: compile E0118
fn read_len(b: borrow Bytes): Int { bytes_len(b) }
fn write_at(b: var Bytes, idx: Int) { bytes_set(b, idx - 1, 7); }
fn main() {
    var b = bytes_new(4);
    write_at(b, read_len(b));
}
```

Unforgeable `opaque` witness (`E0706`) — `std/caiman.toml` marks `Principal` and `Granted` opaque; construct them only via `acl_tab_find` and `acl_authorize`:

```cm
// expect: compile E0706
import std.acl;
fn main() {
    let g = Granted { who: 1, perm: 1, policy: 0 };
    print(acl_granted_perm(g));
}
```

`// modes: new`, `Result[E, T]` (error-first), `is` / `is not`, `examples`, and non-hollow `test`:

```cm
// modes: new
enum ParseErr { Empty, BadByte }
impl Error for ParseErr { code: "E_PARSE", retryable: false, personal: false }

fn sum_bytes(b: Bytes): Int {
    var s = 0;
    for i in 0..bytes_len(b) { s = s + widen(bytes_get(b, i)); }
    s
}

fn first_or_err(b: Bytes): Result[ParseErr, Int] {
    if bytes_len(b) == 0 { return Err(ParseErr::Empty); }
    let v = widen(bytes_get(b, 0));
    if v == 0 { Err(ParseErr::BadByte) } else { Ok(v) }
}

fn bump_last(var b: Bytes, d: UInt8) {
    let idx = bytes_len(b) - 1;
    bytes_set(b, idx, d);
}

fn is_ok_val(r: Result[ParseErr, Int], want: Int): Bool {
    r is Ok(v) && v == want
}

examples first_or_err {
    (bytes_new(0)) => Err(Empty);
    (bytes_from_str("A")) => Ok(65);
}

test "modes and is-patterns" {
    var buf = bytes_from_str("ab");
    bump_last(buf, 99);
    check sum_bytes(buf) == 97 + 99;
    let res = first_or_err(buf);
    check is_ok_val(res, 97);
    check first_or_err(bytes_new(0)) is not Ok(_);
}
```

Linear `resource type` with `on_unwind` and `with` automatic close on all exit paths:

```cm
enum LeaseErr { Busy }
impl Error for LeaseErr { code: "E_LEASE", retryable: false, personal: false }

resource type Lease closes LeaseErr {
    id: Int,
    on_unwind(self) { discard self.close(); }
}

fn acquire(id: Int): Result[LeaseErr, Lease] {
    if id <= 0 { Err(LeaseErr::Busy) } else { Ok(Lease { id: id }) }
}

fn read_lease(id: Int): Result[LeaseErr, Int] {
    with r = acquire(id)? { Ok(r.id * 10) }
}

test "linear resource cleanup" {
    check read_lease(3) == Ok(30);
    check read_lease(0) is Err(Busy);
}
```

Lexical `arena` budget (`bytes_new_in` charges `16 + n` rounded up to 8) + bounded `channel` and `cancel`:

```cm
fn worker(ch: Channel[Int]) with Suspend {
    var i = 1;
    while true {
        discard send(ch, i);
        i = i + 1;
    }
}

pub fn main() with Spawn, Suspend {
    var total = 0;
    arena scratch budget 64 {
        var tmp = bytes_new_in(scratch, 16);
        bytes_set(tmp, 0, 40);
        total = widen(bytes_get(tmp, 0));
    }
    let ch = channel(2, Block);
    let h = spawn worker(ch.clone());
    let a = recv(ch);
    cancel(h);
    yield();
    print(total + a);
}
```

Keep CPU work pure. For repeatable I/O, use an `idempotent fn` and pass an `IdempotencyKey` that stays stable across retries. Give each chunk its own key. Use bounded channels for backpressure and `std.obs` gauges for queue lag. Recipe 021 includes the worker, rollback and counters.

`Classified[T]` (`Int`/`Str`, not a `with` effect): `classify(x)` blocks `print`/`log` (`E0406`), `disk_write` (`E1002`), `==` (`E1401`); use `std.classified` (`cls_mask_last`, `cls_same_*`, `cls_reveal_*` -> `RevealEntry`):

```cm
// expect: compile E0406
pub fn main() {
    let pan = classify("4111111111111111");
    print(pan);
}
```

## 4. Collections and service boundaries

Use `x => expression` for a closure. Consume a lazy `std/iter` pipeline with a terminal operation such as `fold`. Prefer a named function for a callback shared across sites.

```cm
pub fn main() {
    let samples = [2, 5, 8];
    let total = samples.iter()
        .filter(x => x > 2)
        .map(x => x * 2)
        .fold(0, (acc, x) => acc + x);
    print(total);
}
```

- For independent work, `import std.par.par;` gives `par_map` over a borrowed vector. Declare `with Spawn, Suspend`. For I/O use `par_map_io` with a context and bounded concurrency. Only retry operations safe to repeat.
- In `std/ctx`, borrow the caller's `Context`. Inside `with ds = ctx_timeout(ctx, 5000)? { ... }` pass `scope_ctx(ds)` to the next call. Check cancellation before expensive work.
- Use `select` with `v <- recv(rx) => v`, `_e <- ctx_done(ctx) => -1` and `after 50 => -2` arms when the result is an `Int`. For `std/syncx`, use `Singleflight` to share one in-flight result per key and `ErrGroup` for a bounded group of operations.
- Preserve causes in `std/err`. Map errors to a safe `Problem` at the edge. Keep private fields out of logs and wire responses. Use `std/middleware` for admission, authorization and outbound filtering.
- Choose `Decimal128` in `std/decimal` for scaled values and specify the rounding rule, e.g. `HalfEven`. In `std/cqrs`, follow `ledger_decide` to validate a command and `ledger_evolve` to apply each accepted event. Keep I/O outside those functions.
- Use `std/h2_server` for HTTP/2 connections and `std/grpc_net` for streaming RPCs. Test with `grpc_loopback_new` before using sockets. Check schemas with `caiman proto check service.proto` and generate codecs with `caiman proto generate service.proto --out gen`.
- Pass dependencies as explicit parameters. For code using `@wire`, check compiler support first and keep request-scoped values out of application-wide objects. Use `dyn Trait` when the caller must choose an implementation at runtime.
- Inspect headers with `caiman bind inspect api.h`. Review ownership and error contracts before binding. Use `caiman lock-check DIR` to verify vendored C sources.

## 5. Verify each change

```sh
caiman check --diagnostics=json file.cm
caiman test file.cm --engine both --seed 42
caiman test file.cm --engine c --leaks
caiman sim --seed 42 file.cm
caiman audit --json file.cm
```

Keep the failing seed. Check the same case with a second seed. Assert computed results for empty, minimum, maximum, malformed and overflow inputs. Use `// expect: compile E####` for rejection examples and `=> panics "msg"` for expected traps. Finish workers and close resources before checking for leaks.

An MCP client can read `caiman://skill/author` and `caiman://recipes/index`, then call `caiman_search_recipes` with a string `query`. In a new workspace review the generated `AGENTS.md` and `.mcp.json` before enabling tools.
