# Caiman Authoring Skill (AI Agents & External Developers)

Status: current
Area: guide
Covers: docs/spec/LANGUAGE_GUIDE.md, docs/spec/ERROR_CODES.md, tools/check_recipes.py

Load this skill before writing `.cm` code; check errors with `$CAIMAN_PROTO --diagnostics=json`, never guess Rust/Go/TS syntax.
Concepts & architecture: see `docs/design/LANGUAGE_GLOSSARY_AND_CONCEPTS.md` and `docs/research/CAIMAN_FLOOR2_SYSTEMS_WHITEPAPER.md`.

## 1. Layer 0-3 vs Layer 4 Split

- **Layer 0-3 (Plain, value-like — never move, copy freely):** `Int` (64-bit), `Float` (64-bit), `UInt8`..`UInt64`, `Int8`..`Int64`, `Bool`, `Str`, plain `struct`, plain `enum`, and `Option[T]` / `Result[E, T]` with plain payloads. Passing or returning these never moves or invalidates a binding.
- **Layer 4 (Owned / linear / scoped):** `Bytes`, `Vec[T]`, `unique type`, `resource type`, foreign handles, `arena` regions (`T@a`), and any `struct`/`enum`/`Option`/`Result` holding one. Only Layer 4 types follow ownership, mode, and region rules.

**Syntax quick-check (no Rust/Go/TS):** No `0xFF` hex literals, `/* */` comments, tuples, bare `return;` in `Unit` fns, `if let`/`while let`/`let ... else`, or `Int`+`Float`/`UInt8` mixing (`widen`, `cv_to_u8`, `float`, `to_int`). `Str` has only `+` and `len(s)` (UTF-8 bytes; use `Bytes` for slicing). Keep `std.*` imports lean (`warning[W1505]` > 400 `std` items).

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

`map_cpu` (pure loop, 0 heap alloc) vs `map_io` (`idempotent fn` + `IdempotencyKey`, `E0408`) + `channel(..., Block)` + `std.obs`:

```cm
import std.obs;

struct IdempotencyKey { req_id: Int, chunk_id: Int }

fn map_cpu(n: Int): Int {
    var s = 0;
    for i in 0..n { s = s + i; }
    s
}

idempotent fn map_io(key: IdempotencyKey, v: Int): Int {
    key.req_id + key.chunk_id + v
}

fn worker(req: Int, jobs: Channel[Int], out: Channel[Int]) with Suspend {
    while true {
        let cid = recv(jobs);
        if cid < 0 { break; }
        let v = map_cpu(cid + 1);
        discard send(out, map_io(IdempotencyKey { req_id: req, chunk_id: cid }, v));
    }
}

pub fn main() with Spawn, Suspend {
    var reg = obs_reg_new(2);
    let done = obs_counter(reg, "chunks_total");
    let lag = obs_gauge(reg, "queue_lag");
    let jobs = channel(2, Block);
    let out = channel(2, Block);
    spawn worker(10, jobs.clone(), out.clone());
    for i in 1..3 { discard send(jobs, i); obs_set(reg, lag, i); }
    discard send(jobs, -1);
    var acc = 0;
    for k in 0..2 { acc = acc + recv(out); obs_add(reg, done, 1); obs_set(reg, lag, 1 - k); }
    print(acc, obs_value(reg, done), obs_value(reg, lag));
}
```

`Classified[T]` (`Int`/`Str`, not a `with` effect): `classify(x)` blocks `print`/`log` (`E0406`), `disk_write` (`E1002`), `==` (`E1401`); use `std.classified` (`cls_mask_last`, `cls_same_*`, `cls_reveal_*` -> `RevealEntry`):

```cm
// expect: compile E0406
pub fn main() {
    let pan = classify("4111111111111111");
    print(pan);
}
```

## 4. Agent Verification Loop

Run from repo root (`CAIMAN_STD_ROOT="$PWD/std"` for an external `$CAIMAN_PROTO`):

```bash
export CAIMAN_STD_ROOT="$PWD/std"
caiman-proto --diagnostics=json file.cm               # structured compile/run errors
caiman-proto test file.cm --engine both               # interp + C parity
caiman-proto test file.cm --engine c --leaks          # live == 0 on non-panic units
CAIMAN_SEED=1 caiman-proto --run-c file.cm            # deterministic schedule/clock (also try 2)
caiman-proto --run-c --test-clock file.cm             # virtual clock via test_clock_advance(ms)
caiman-proto --audit --json file.cm                   # effects, peers, discards, reveals (--audit --diff on PV-3A)
```

**Non-hollow test rules (`PV-3B`):** Assert computed results across empty, min, max, malformed, and compile-fail (`// expect: compile E####`, `=> panics "msg"`) cases. Never write tautologies (`check true`, `check 1 == 1`, `check x == x`, `let v = 1; check v == 1`, `if false`), and never leave a `channel(...)` unowned at `--leaks` exit without finishing workers or closing resources.
