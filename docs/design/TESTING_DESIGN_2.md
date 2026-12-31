# TESTING_DESIGN_2: feel first, then capability (second pass on DECISIONS 103.30, 103.31)

Status: draft
Area: language testing
Covers: docs/design/TESTING_DESIGN.md

Author: Fable, 2026-10-12. Read: docs/design/TESTING_DESIGN.md (the first pass), DECISIONS 103.30, 103.31, 103.29, 70.1; docs/spec/LANGUAGE_GUIDE.md sections 1 to 9, 12, 14, 16; lanes/done/037-FABLE-SYNTAX-REVIEW.md; lanes/queue/039, 040; `interp.rs` `SimConfig`; GRAMMAR.ebnf (tuples and `defer` are in the grammar, not in the prototype; no function types, so no closures yet). Owner feedback: the first pass looks complex and awful; testing must be simple, fast, pragmatic, strong, with fixtures, in the language, friendly to people, easy for the compiler to capture, ideally remarkable; show complete examples. Hard constraint from the architect: **at most three new keywords or constructs** beyond the language (enums, `match`, `for` over lists of tuples, functions, `defer`, `?`, closures later), and a mandatory plain-code candidate 0 shown first. All syntax is provisional. Prior-art statements are from memory and unverified.

## 0. Verdict

**Candidate 0 plus one addition wins: `test "name" { }`, `check e;`, and `examples f { in => out; }`. Three constructs, budget spent exactly.** Tables are lists of tuples in a `for`; fixtures are functions; a scenario is sequential code with `defer`; a tree of states is a set of tests sharing builder functions; properties are a library `forall` once closures exist, and until then an `any` cell inside `examples`, which also gives shrinking and a promotable row. The remarkable part is the failure: the row printed as values, every sub-expression of the failed check, the simulator trace since the last passing check, and a replay line; for an `examples` row, a line in table syntax that `--promote` appends.

The first pass was right about the machinery (same file, compiler-owned assertion with value capture, one unit per process, simulator by default, both engines, matrix from tests) and wrong about the surface: about fourteen forms, two assertion words, string metadata (`name` columns), pytest's fixture model (`teardown`, scopes, injection by type) carried into a language whose unit is a disposable process, and a `compile_fail` block that nests a program that must not parse inside one that must.

## 1. Constraints, restated

- *Budget*: three constructs. A construct is anything the parser or checker learns: a keyword, a clause on an item, a cell form. Words legal only inside one construct's rows (`is`, `panics`, `any`) are counted as part of it below, and the count is shown per candidate so the owner can disagree.
- *Simple*: the guide explains testing in one paragraph (5.5). *Compiler capture*: the calculus has about 400 words of headroom (101.1); three short rules, no new typing machinery, no run-time string resolution.
- *Fixtures*: a state is a value; building one is a function; composing states is calling functions. Testing adds no second mechanism.
- *Fast and strong*: one unit, one process (C) or one fresh interpreter with a fresh simulated disk; both engines; seeds; sanitizers; per-unit addressability. Kept from the first pass.
- *Not a C# situation*: Caiman has no closures, so a Go-style library cannot exist today; whatever the base is, it must be good at fifty rows, because nobody can write a replacement.
- *Candidate 0 presumes* lists of tuples, `for` over them, and `defer`, none of which the prototype has; they are accepted or in the grammar and are language work, not testing work.

## 2. The four scenarios: subjects

```
// A. durations: "10s" "5m" "2h" "1d" -> seconds. The count uses 64-bit arithmetic, so a huge count stops the program.
enum DurError { Empty, NoUnit, BadUnit(Int), BadDigit(Int) }
impl Error for DurError { code: "E_DUR", retryable: false, personal: false }
fn parse_dur(s: Str): Result[DurError, Int]

// B, C. key-value log: std/frame.cm records on a file, in-memory index, newest wins, fixed index capacity
enum KvErr { Missing, Full, Io(IoErr) }
fn kv_open(path: Str): Result[KvErr, KvLog] with Disk       // rebuilds the index; a torn tail is skipped
fn kv_put(log: var KvLog, key: Str, val: Int): Result[KvErr, Int] with Disk
fn kv_get(log: borrow KvLog, key: Str): Result[KvErr, Int]
fn kv_sync(log: var KvLog): Result[KvErr, Int] with Disk
fn kv_reopen(log: var KvLog): Result[KvErr, Int] with Disk  // close and open in place
fn kv_count(log: borrow KvLog): Int                           // distinct keys
fn kv_valid(log: borrow KvLog): Bool                          // every indexed record has a good CRC
fn kv_close(log: KvLog): Result[KvErr, Int] with Disk
// simulator intrinsics (switches on the SimConfig that exists), test builds only:
fn sim_power_cut() with Disk            fn sim_torn_writes(on: Bool)
fn sim_power_cut_after_writes(n: Int)   fn sim_reset() with Disk      // fresh disk

// D. unsigned varint, 1 to 10 bytes
fn vu_put(w: var Bytes, n: Int)
fn vu_get(b: borrow Bytes, pos: Int): Result[VarErr, Int]      // VarErr { Short, TooLong }
fn vu_len(n: Int): Int
```

## 3. Candidates

### 3.0 Candidate 0: plain code core (`test`, `check`; budget 2)

`test "name" { }` is a unit; `?` is allowed in it and an `Err` fails it. `check e;` records a failure and continues (Go's `t.Errorf` model, which a table loop needs); a panic or `?` aborts. On failure the message prints every sub-expression of `e` and, when the check sits inside a `for`, the loop's bound names and values: the tuple is the row's name.

```
test "parse_dur" {
    for (s, want) in [
        ("10s",  Ok(10)),
        ("0s",   Ok(0)),
        ("5m",   Ok(300)),
        ("90m",  Ok(5400)),
        ("2h",   Ok(7200)),
        ("1d",   Ok(86400)),
        ("",     Err(DurError::Empty)),
        ("10",   Err(DurError::NoUnit)),
        ("10x",  Err(DurError::BadUnit(120))),
        ("x5s",  Err(DurError::BadDigit(120))),
        ("5 m",  Err(DurError::BadDigit(32))),
    ] {
        check parse_dur(s) == want;
    }
}

// A stop ends the unit, so a panic cannot be a row. It needs a separate test and a clause: the first extra word.
test "parse_dur overflow stops the program" panics "integer overflow" {
    discard parse_dur("9223372036854775807h");
}
```

```
enum Setup { Fresh, Three, Overwritten, Reopened, ReopenedOverwritten, OverwrittenReopened, Full }

// The test owns the log; builders mutate it through `var`, so `?` inside them is fine (the caller closes).
fn apply(log: var KvLog, s: Setup): Result[KvErr, Int] with Disk {
    match s {
        Fresh => Ok(0),
        Three => { kv_put(log, "k1", 1)?; kv_put(log, "k2", 2)?; kv_put(log, "k3", 3) },
        Overwritten => { apply(log, Setup::Three)?; kv_put(log, "k2", 9) },
        Reopened => { apply(log, Setup::Three)?; kv_reopen(log) },
        ReopenedOverwritten => { apply(log, Setup::Overwritten)?; kv_reopen(log) },
        OverwrittenReopened => { apply(log, Setup::Reopened)?; kv_put(log, "k2", 9) },
        Full => { for i in 0..KV_INDEX_CAP { kv_put(log, int_str(i), i)?; } Ok(0) },
    }
}

test "get on an empty log is Missing" {
    let log = kv_open("t.log")?;
    defer discard kv_close(log);
    check kv_get(log, "k1") is Err(Missing);
    check kv_count(log) == 0;
}

test "k2 reads the newest value in every state" {
    for (setup, want) in [
        (Setup::Three,               Ok(2)),
        (Setup::Overwritten,         Ok(9)),
        (Setup::Reopened,            Ok(2)),
        (Setup::ReopenedOverwritten, Ok(9)),
        (Setup::OverwrittenReopened, Ok(9)),
    ] {
        sim_reset();                                   // rows share the unit's disk; forget this and rows depend on order
        let log = kv_open("t.log")?;
        defer discard kv_close(log);
        apply(log, setup)?;
        check kv_get(log, "k2") == want;
    }
}

test "count is the number of distinct keys" {
    for (setup, want) in [(Setup::Fresh, 0), (Setup::Three, 3), (Setup::Overwritten, 3), (Setup::ReopenedOverwritten, 3)] {
        sim_reset();
        let log = kv_open("t.log")?;
        defer discard kv_close(log);
        apply(log, setup)?;
        check kv_count(log) == want;
    }
}

test "put on a full log is Full and damages nothing" {
    let log = kv_open("t.log")?;
    defer discard kv_close(log);
    apply(log, Setup::Full)?;
    check kv_put(log, "extra", 1) is Err(Full);
    check kv_get(log, "0") == Ok(0);
}

test "put then get" {
    for (key, val) in [("k1", 10), ("k9", 90), ("", 0)] {
        sim_reset();
        let log = kv_open("t.log")?;
        defer discard kv_close(log);
        apply(log, Setup::Three)?;
        kv_put(log, key, val)?;
        check kv_get(log, key) == Ok(val);
    }
}
```

```
fn write_two(log: var KvLog): Result[KvErr, Int] with Disk { kv_put(log, "a", 1)?; kv_put(log, "b", 2) }

test "synced records survive a power cut" {
    let log = kv_open("t.log")?;
    defer discard kv_close(log);
    write_two(log)?;
    kv_sync(log)?;
    sim_power_cut();
    let r = kv_open("t.log")?;
    defer discard kv_close(r);
    check kv_get(r, "a") == Ok(1);
    check kv_get(r, "b") == Ok(2);
    check kv_count(r) == 2;
}

test "an unsynced cut keeps a valid prefix" {
    let log = kv_open("t.log")?;
    defer discard kv_close(log);
    write_two(log)?;
    sim_power_cut();
    let r = kv_open("t.log")?;                               // a cut loses records, never the file
    defer discard kv_close(r);
    check kv_valid(r);
    check kv_count(r) == 0 || kv_get(r, "a") == Ok(1);      // if anything survived, `a` did
}

test "writes after recovering from an unsynced cut survive the next cut" {
    let log = kv_open("t.log")?;
    defer discard kv_close(log);
    write_two(log)?;
    sim_power_cut();
    let r = kv_open("t.log")?;
    defer discard kv_close(r);
    let before = kv_count(r);
    kv_put(r, "c", 3)?;
    kv_sync(r)?;
    sim_power_cut();
    let r2 = kv_open("t.log")?;
    defer discard kv_close(r2);
    check kv_get(r2, "c") == Ok(3);
    check kv_count(r2) == before + 1;
}

test "an overwrite after recovery wins" {
    let log = kv_open("t.log")?;
    defer discard kv_close(log);
    write_two(log)?;
    sim_power_cut();
    let r = kv_open("t.log")?;
    defer discard kv_close(r);
    kv_put(r, "a", 7)?;
    kv_sync(r)?;
    sim_power_cut();
    let r2 = kv_open("t.log")?;
    defer discard kv_close(r2);
    check kv_get(r2, "a") == Ok(7);
}

test "a torn sync leaves a valid log" {
    let log = kv_open("t.log")?;
    defer discard kv_close(log);
    write_two(log)?;
    sim_torn_writes(true);
    kv_sync(log)?;
    sim_power_cut();
    let r = kv_open("t.log")?;
    defer discard kv_close(r);
    check kv_valid(r);
    check kv_count(r) <= 2;
}

test "a cut during the second sync never loses the first" {
    let log = kv_open("t.log")?;
    defer discard kv_close(log);
    write_two(log)?;
    kv_sync(log)?;
    kv_put(log, "a", 7)?;
    sim_power_cut_after_writes(1);
    discard kv_sync(log);                                    // the sync itself is cut
    let r = kv_open("t.log")?;
    defer discard kv_close(r);
    check kv_valid(r);
    check kv_get(r, "a") == Ok(1) || kv_get(r, "a") == Ok(7);
    check kv_get(r, "b") == Ok(2);
}
```

```
fn roundtrips(n: Int): Bool {
    var w = io_w_new(10);
    vu_put(w, n);
    bytes_len(w) == vu_len(n) && vu_get(w, 0) == Ok(n)
}

test "varint roundtrip" {
    for n in [0, 1, 127, 128, 16383, 16384, 9223372036854775807,
              34359738368] {                                  // 2^35: pasted by hand from a failing draw, seed 0x3f21
        check roundtrips(n);
    }
    var g = tg_new(seed());                                    // std/testing.cm: seeded generator; seed() is the runner's
    for i in 0..200 {
        let n = tg_int(g, 0, 9223372036854775807);
        check roundtrips(n);                                  // the failing n is printed; it is not shrunk
    }
    // with closures: forall_int(0, 9223372036854775807, roundtrips), shrinking inside the library
}

test "a truncated varint is Short" {
    var g = tg_new(seed());
    for i in 0..200 {
        let n = tg_int(g, 0, 9223372036854775807);
        var w = io_w_new(10);
        vu_put(w, n);
        let cut = tg_int(g, 0, bytes_len(w) - 1);
        let head = bd_sub(w, 0, cut);
        check vu_get(head, 0) is Err(Short);
    }
}
```

Where candidate 0 hurts, honestly:

1. **A table is one unit.** A `?` or a stop in row 7 hides rows 8 to 50; rows do not run in parallel or in their own process; a row's identity is an iteration index that shifts when a row is inserted above it. The replay is the whole test.
2. **A panic cannot be a row.** It needs its own test and a `panics` clause, which is already a third construct.
3. **Rows share the unit's simulated disk.** Every stateful loop starts with `sim_reset()`; forgetting it makes rows order-dependent, silently.
4. **Many states do not hurt.** An enum plus one `match` builder reads well, composes by recursion, prints in the failure (`setup = ReopenedOverwritten`) and is shrinkable later. This is the first pass's cased fixture without a construct.
5. **Branching scenarios repeat the prefix.** Six tests carry four to six identical lines each, or split them into `var`-parameter builders; the tree is invisible and a change to the prefix is six edits. Tolerable at depth two, which is what the broker needs.
6. **Properties are weak until closures.** A hand loop with a seeded generator, no shrinking (the failing draw is 7301846297301, not 2^35), and promotion is a hand paste into the list. A library `forall` fixes shrinking, not promotion: the tool has no table to write into.
7. **Fifty rows read at 4 of 5**: tuple parentheses and `Err(DurError::Empty)` per row, since expression position needs the qualified name (lane 037).

### 3.1 Candidate i: blocks and tables (the first pass; budget about 14)

`test "name" cases` with a typed header and a mandatory `name` column; `Outcome` columns; `expect` and `require`; `fixture fn` resolved by parameter type and name, with `teardown` and cased fixtures; `scenario`, `step`, `checkpoint`, `branch`; `for any`. Shown so the owner can see it against 3.0.

```
test "parse_dur" cases {
    | name           | s: Str                  | want: Outcome[Result[DurError, Int]] |
    | seconds        | "10s"                   | Ok(Ok(10))                           |
    | zero           | "0s"                    | Ok(Ok(0))                            |
    | minutes        | "5m"                    | Ok(Ok(300))                          |
    | ninety minutes | "90m"                   | Ok(Ok(5400))                         |
    | hours          | "2h"                    | Ok(Ok(7200))                         |
    | days           | "1d"                    | Ok(Ok(86400))                        |
    | empty          | ""                      | Ok(Err(DurError::Empty))             |
    | no unit        | "10"                    | Ok(Err(DurError::NoUnit))            |
    | bad unit       | "10x"                   | Ok(Err(DurError::BadUnit(120)))      |
    | letter first   | "x5s"                   | Ok(Err(DurError::BadDigit(120)))     |
    | space inside   | "5 m"                   | Ok(Err(DurError::BadDigit(32)))      |
    | overflow       | "9223372036854775807h"  | Panics("integer overflow")           |
} {
    expect outcome { parse_dur(s) } == want;
}
```

```
fixture fn fresh(): unique KvLog with Disk { kv_open("t.log")? } teardown(log) { discard kv_close(log); }
fixture fn three(): unique KvLog with Disk {
    let log = kv_open("t.log")?;
    kv_put(log, "k1", 1)?; kv_put(log, "k2", 2)?; kv_put(log, "k3", 3)?;
    log
} teardown(log) { discard kv_close(log); }
fixture fn store(state: Setup): unique KvLog with Disk cases {
    | name                 | state: Setup               |
    | three                | Setup::Three               |
    | overwritten          | Setup::Overwritten         |
    | reopened             | Setup::Reopened            |
    | reopened overwritten | Setup::ReopenedOverwritten |
    | overwritten reopened | Setup::OverwrittenReopened |
} { let log = kv_open("t.log")?; apply(log, state)?; log } teardown(log) { discard kv_close(log); }

test "get on empty is missing" (fresh: unique KvLog) {
    expect kv_get(fresh, "k1") is Err(Missing);
    expect kv_count(fresh) == 0;
}
test "k2 reads the newest value" (store: unique KvLog) { expect kv_get(store, "k2") is Ok(_); }   // five units; the value is lost
test "count is distinct keys" (store: unique KvLog) { expect kv_count(store) == 3; }
test "put on a full log" (full: unique KvLog) { expect kv_put(full, "extra", 1) is Err(Full); }
test "put then get" (three: unique KvLog) cases {
    | name   | key: Str | val: Int |
    | update | "k1"     | 10       |
    | new    | "k9"     | 90       |
    | empty  | ""       | 0        |
} {
    kv_put(three, key, val)?;
    expect kv_get(three, key) == Ok(val);
}
```

```
scenario "log survives power cuts" with Disk {
    let log = kv_open("t.log")?;
    step "write two" { kv_put(log, "a", 1)?; kv_put(log, "b", 2)?; }
    checkpoint "written";
    branch "synced" {
        kv_sync(log)?; sim_power_cut();
        let r = kv_open("t.log")?;
        expect kv_get(r, "b") == Ok(2); expect kv_count(r) == 2;
    }
    branch "unsynced" {
        sim_power_cut();
        let r = kv_open("t.log")?;
        expect kv_count(r) == 0 || kv_get(r, "a") == Ok(1);
        checkpoint "recovered";
        branch "write after recovery" {
            kv_put(r, "c", 3)?; kv_sync(r)?; sim_power_cut();
            let r2 = kv_open("t.log")?;
            expect kv_get(r2, "c") == Ok(3);
        }
        branch "overwrite after recovery" {
            kv_put(r, "a", 7)?; kv_sync(r)?; sim_power_cut();
            expect kv_get(kv_open("t.log")?, "a") == Ok(7);
        }
    }
    branch "torn sync" {
        sim_torn_writes(true); kv_sync(log)?; sim_power_cut();
        expect kv_valid(kv_open("t.log")?);
    }
    branch "cut during second sync" {
        kv_sync(log)?; kv_put(log, "a", 7)?; sim_power_cut_after_writes(1); discard kv_sync(log);
        let r = kv_open("t.log")?;
        expect kv_valid(r); expect kv_get(r, "b") == Ok(2);
    }
}
```

```
test "varint roundtrip" for any (n: Int in 0..9223372036854775807) {
    var w = io_w_new(10);
    vu_put(w, n);
    expect bytes_len(w) == vu_len(n);
    expect vu_get(w, 0) == Ok(n);
}
test "varint 2^35" { expect roundtrips(34359738368); }      // the regression has no home inside the property
test "truncated varint is Short" for any (n: Int in 0..9223372036854775807, cut: Int in 0..9) {
    var w = io_w_new(10);
    vu_put(w, n);
    if cut < bytes_len(w) { let head = bd_sub(w, 0, cut); expect vu_get(head, 0) is Err(Short); }
}
```

Against 3.0: it buys per-row units, panic rows and shrinking, and pays with `Ok(Ok(10))`, twelve invented names, fixtures told apart by parameter name (pytest's rule in disguise), `teardown` on every fixture, five scenario words where plain code needed none, and a cased-fixture table that is the `Setup` enum written twice.

### 3.2 Candidate ii: examples and laws on the function (budget 3: `examples`, `laws`, `fixture fn`)

No test bodies. A function carries `examples` (the signature is the header) and `laws`; states are functions called in the arguments.

```
examples parse_dur {
    "10s"  => Ok(10);
    "0s"   => Ok(0);
    "5m"   => Ok(300);
    "90m"  => Ok(5400);
    "2h"   => Ok(7200);
    "1d"   => Ok(86400);
    ""     => Err(Empty);
    "10"   => Err(NoUnit);
    "10x"  => Err(BadUnit(120));
    "x5s"  => Err(BadDigit(120));
    "5 m"  => Err(BadDigit(32));
    "9223372036854775807h" => panics "integer overflow";
}
```

```
fixture fn opened(s: Setup): unique KvLog { let log = kv_open("t.log")?; apply(log, s)?; log }
fixture fn after_put(log: unique KvLog, key: Str, val: Int): unique KvLog { kv_put(log, key, val)?; log }

examples kv_get {
    (opened(Fresh), "k1")                        => Err(Missing);
    (opened(Three), "k2")                        => Ok(2);
    (opened(Overwritten), "k2")                  => Ok(9);
    (opened(Reopened), "k2")                     => Ok(2);
    (opened(ReopenedOverwritten), "k2")          => Ok(9);
    (opened(OverwrittenReopened), "k2")          => Ok(9);
    (after_put(opened(Three), "k1", 10), "k1")   => Ok(10);
    (after_put(opened(Three), "k9", 90), "k9")   => Ok(90);
    (after_put(opened(Three), "", 0), "")        => Ok(0);
}
examples kv_count {
    opened(Fresh)                 => 0;
    opened(Three)                 => 3;
    opened(Overwritten)           => 3;
    opened(ReopenedOverwritten)   => 3;
}
examples kv_put { (opened(Full), "extra", 1) => Err(Full); }
laws kv_get { for any (key: Str, val: Int) { kv_get(after_put(opened(Three), key, val), key) == Ok(val) } }
```

```
fixture fn written(): unique KvLog { let log = kv_open("t.log")?; write_two(log)?; log }
fixture fn synced_then_cut(): unique KvLog { let log = written(); kv_sync(log)?; sim_power_cut(); kv_open("t.log")? }
fixture fn cut_before_sync(): unique KvLog { let log = written(); sim_power_cut(); kv_open("t.log")? }
fixture fn torn_sync(): unique KvLog { let log = written(); sim_torn_writes(true); kv_sync(log)?; sim_power_cut(); kv_open("t.log")? }
fixture fn recovered_then_cut_again(): unique KvLog {
    let r = cut_before_sync(); kv_put(r, "c", 3)?; kv_sync(r)?; sim_power_cut(); kv_open("t.log")?
}
examples kv_get {
    (synced_then_cut(), "a")           => Ok(1);
    (synced_then_cut(), "b")           => Ok(2);
    (recovered_then_cut_again(), "c")  => Ok(3);
}
examples kv_count { synced_then_cut() => 2;  cut_before_sync() => is 0 | 1 | 2; }
examples kv_valid { cut_before_sync() => true;  torn_sync() => true;  recovered_then_cut_again() => true; }
// Not expressible: "if anything survived the unsynced cut, then `a` did". That needs a body.
```

```
laws vu_get {
    for any (n: Int in 0..9223372036854775807) { vu_get(encoded(n), 0) == Ok(n) }
    for any (n: Int in 0..9223372036854775807) { bytes_len(encoded(n)) == vu_len(n) }
    for any (n: Int in 0..9223372036854775807, cut: Int in 0..9) where cut < vu_len(n) { vu_get(bd_sub(encoded(n), 0, cut), 0) is Err(Short) }
}
examples vu_get {
    (encoded(34359738368), 0) => Ok(34359738368);     // regression: 2^35, found by the first law, seed 0x3f21
    (encoded(0), 0)           => Ok(0);
    (bytes_new(0), 0)         => Err(Short);
}
```

Scenario A is the best of any candidate: no header, no names, the panic row is one word. B reads inside-out past three steps and needs `after_put` because an example cannot hold a statement. C breaks: the conditional check has no example form and the tree flattens into functions whose names encode the path. The form is remarkable for pure functions and incomplete for the other half of a program, so a second form arrives later anyway.

### 3.3 Candidate iii: tests are functions, the runner supplies the arguments (budget 6)

`test fn name(params) [cases { rows }] { body }`: a parameter is supplied by a row (no default), by its default expression (fixtures are functions written in the parameter list), or by `any` in a row. One row per line, the line is the row's name. `fixture fn` may use `?`. `branch ident { }` makes a tree whose leaves are units re-running the prefix. This was my own first answer before the budget; it is kept because its ideas (row equals line, default expressions, `any` cells) survive into the recommendation, and because it shows what the budget is buying.

```
test fn parse_dur_cases(s: Str, want: Outcome[Result[DurError, Int]]) cases {
    "10s",                   Returns(Ok(10));
    "0s",                    Returns(Ok(0));
    "5m",                    Returns(Ok(300));
    "90m",                   Returns(Ok(5400));
    "2h",                    Returns(Ok(7200));
    "1d",                    Returns(Ok(86400));
    "",                      Returns(Err(Empty));
    "10",                    Returns(Err(NoUnit));
    "10x",                   Returns(Err(BadUnit(120)));
    "x5s",                   Returns(Err(BadDigit(120)));
    "5 m",                   Returns(Err(BadDigit(32)));
    "9223372036854775807h",  Panics("integer overflow");
} {
    expect outcome { parse_dur(s) } == want;
}
```

```
fixture fn fresh(): unique KvLog { kv_open("t.log")? }
fixture fn with_three(log: unique KvLog = fresh()): unique KvLog { apply(log, Setup::Three)?; log }
fixture fn overwritten(log: unique KvLog = with_three()): unique KvLog { kv_put(log, "k2", 9)?; log }
fixture fn reopened(log: unique KvLog = with_three()): unique KvLog { kv_reopen(log)?; log }

test fn get_missing_on_empty(log: var KvLog = fresh()) {
    expect kv_get(log, "k1") is Err(Missing);
    expect kv_count(log) == 0;
}
test fn get_known_key(log: var KvLog, want: Result[KvErr, Int]) cases {
    with_three(),                 Ok(2);
    overwritten(),                Ok(9);
    reopened(),                   Ok(2);
    reopened(overwritten()),      Ok(9);
    overwritten(reopened()),      Ok(9);
} {
    expect kv_get(log, "k2") == want;
}
test fn count_is_distinct_keys(log: var KvLog, want: Int) cases {
    fresh(), 0;    with_three(), 3;    overwritten(), 3;    reopened(overwritten()), 3;
} {
    expect kv_count(log) == want;
}
test fn put_then_get(log: var KvLog = with_three(), key: Str, val: Int) cases {
    "k1", 10;
    "k9", 90;
    "",   0;
    any,  any;
} {
    kv_put(log, key, val)?;
    expect kv_get(log, key) == Ok(val);
}
```

```
test fn log_survives_power_cuts() {
    let log: unique KvLog = kv_open("t.log")?;
    write_two(log)?;
    branch synced {
        kv_sync(log)?; sim_power_cut();
        let r = kv_open("t.log")?;
        expect kv_get(r, "a") == Ok(1); expect kv_get(r, "b") == Ok(2); expect kv_count(r) == 2;
    }
    branch unsynced {
        sim_power_cut();
        let r = kv_open("t.log")?;
        expect kv_valid(r);
        expect kv_count(r) == 0 || kv_get(r, "a") == Ok(1);
        branch write_after_recovery {
            let before = kv_count(r);
            kv_put(r, "c", 3)?; kv_sync(r)?; sim_power_cut();
            let r2 = kv_open("t.log")?;
            expect kv_get(r2, "c") == Ok(3); expect kv_count(r2) == before + 1;
        }
        branch overwrite_after_recovery {
            kv_put(r, "a", 7)?; kv_sync(r)?; sim_power_cut();
            let r2 = kv_open("t.log")?;
            expect kv_get(r2, "a") == Ok(7);
        }
    }
    branch torn_sync {
        sim_torn_writes(true); kv_sync(log)?; sim_power_cut();
        let r = kv_open("t.log")?;
        expect kv_valid(r); expect kv_count(r) <= 2;
    }
    branch cut_during_second_sync {
        kv_sync(log)?; kv_put(log, "a", 7)?; sim_power_cut_after_writes(1); discard kv_sync(log);
        let r = kv_open("t.log")?;
        expect kv_valid(r); expect kv_get(r, "b") == Ok(2);
    }
}
```

```
test fn vu_roundtrip(n: Int) cases {
    any in 0..9223372036854775807;
    0; 1; 127; 128; 16383; 16384; 9223372036854775807;
    34359738368;   // 2^35: promoted 2026-10-12 from the `any` row, seed 0x3f21
} {
    expect roundtrips(n);
}
test fn vu_truncated_is_short(n: Int, cut: Int) cases {
    any in 0..9223372036854775807, any in 0..9;
    300, 1;
} {
    var w = io_w_new(10);
    vu_put(w, n);
    if cut < bytes_len(w) { let head = bd_sub(w, 0, cut); expect vu_get(head, 0) is Err(Short); }
}
```

Pleasant everywhere, and twice the budget. What it buys over 3.0: per-row units, `any` with shrinking and promotion, states as expressions, a visible tree. What of that the budget can keep is the question section 5 answers.

## 4. Ratings

Scores 1 to 5 on the scenarios above, not on claims.

| criterion | 0: plain code | i: first pass | ii: examples and laws | iii: supplied parameters |
|---|---|---|---|---|
| budget (constructs) | 2, plus `panics` clause = 3 | about 14 | 3, incomplete | 6 |
| reads with 50 rows | 4: tuples, qualified names | 3: header helps; `name` and `Ok(Ok(..))` hurt | 5 pure; 2 stateful | 4; 5 with examples |
| setup friction | 4: enum plus builder, `defer`, `sim_reset` per row | 3: `fixture fn`, `teardown`, cased fixtures | 2: a wrapper per step | 5 |
| locality | 4: same file | 4 | 5: under the function | 4 |
| failure and next step | 4: values and row tuple; replay the test; promotion by paste | 4: row name, replay seed | 4: example line; paste | 5: row = line, replay, `--promote` |
| fixtures for many states | 4: the `Setup` enum | 3: cased fixtures | 2: nested calls | 5 |
| long and branching scenarios | 3: prefix repeated | 4: a tree, five words | 1 | 5 |
| compiler capture | 5: two rules | 2 | 4 | 4 |
| speed and isolation | 3: a loop is one unit; no per-row process or parallelism | 4 | 4 | 4 |
| remarkable | 3: all in the failure message | 2 | 4 | 4 |

Remarkable mechanisms and what they cost, with whether candidate 0 already has them:

| mechanism | cost | on candidate 0 |
|---|---|---|
| sub-expression values in `check` | medium (let-insertion rewrite; the one piece of compiler code with its own bug surface) | yes |
| row context from the enclosing `for` | cheap (the checker knows the loop bindings) | yes |
| replay one-liner (`caiman test file.cm "name" --seed N`) | free | yes; per row only with `examples` |
| trace since the last passing check (replaces `checkpoint`) | cheap in the interpreter, medium in C | yes |
| failure diff for `Bytes` and `Str` | cheap | yes |
| promote a failure to a row (`--promote`) | cheap once a table has a syntactic home | no: a tuple list in a loop is not addressable; yes with `examples` |
| shrinking | medium | no until a library `forall` (closures) or `any` cells |
| run affected only, `--watch` | medium (reach records per unit, lane 043) | yes |
| examples rendered in `caiman doc` | cheap | needs `examples` |
| both engines differential, sanitizers | free (exist) | yes |

## 5. Recommendation: candidate 0 plus `examples`

Budget: `test`, `check`, `examples`. The `panics` clause on `test` is dropped (a panic row lives in `examples`); `is`, `panics` and `any` are row forms inside `examples`, not constructs. If the owner counts `any` as a fourth, cut it and wait for `forall`; the rest stands.

What `examples` buys that plain code cannot: each row is a unit named by its line, in its own process with a fresh simulated disk, run in parallel, replayable alone; a panic is a row; `any` rows draw, shrink and print a concrete row that `--promote` appends; fifty rows read without parentheses, names or wrappers, and unqualified variants resolve against the function's declared types (the one place the checker has an expected type, R-MAT-5 reused). The pattern that extends it to state is **write the function that builds the state and asks the question, then give it examples**: a property is a `Bool` function with an `any` row expecting `true`.

### 5.1 Final syntax for the four scenarios

Scenario A: the twelve rows of 3.2, verbatim. Scenario C: candidate 0's six tests, verbatim (plain code is right for a long scenario; the tree is the set of names). Scenarios B and D:

```
// B. One function builds the state and asks the question; its examples are the units.
fn get_after(setup: Setup, key: Str): Result[KvErr, Int] with Disk {
    let log = kv_open("t.log")?;
    defer discard kv_close(log);
    apply(log, setup)?;
    kv_get(log, key)
}
examples get_after {
    (Fresh, "k1")                 => Err(Missing);
    (Three, "k2")                 => Ok(2);
    (Overwritten, "k2")           => Ok(9);
    (Reopened, "k2")              => Ok(2);
    (ReopenedOverwritten, "k2")   => Ok(9);
    (OverwrittenReopened, "k2")   => Ok(9);
    (Full, "0")                   => Ok(0);
}

fn count_after(setup: Setup): Int with Disk {
    let log = kv_open("t.log")?;
    defer discard kv_close(log);
    apply(log, setup)?;
    kv_count(log)
}
examples count_after { Fresh => 0;  Three => 3;  Overwritten => 3;  ReopenedOverwritten => 3; }

fn put_after(setup: Setup, key: Str, val: Int): Result[KvErr, Int] with Disk {
    let log = kv_open("t.log")?;
    defer discard kv_close(log);
    apply(log, setup)?;
    kv_put(log, key, val)?;
    kv_get(log, key)
}
examples put_after {
    (Three, "k1", 10)   => Ok(10);
    (Three, "k9", 90)   => Ok(90);
    (Three, "", 0)      => Ok(0);
    (Full, "extra", 1)  => Err(Full);
    (any, any, any)     => is Ok(_) | Err(Full);        // or-pattern: in the grammar, not in the prototype
}

test "put on a full log damages nothing" {                  // two checks on one state: plain code
    let log = kv_open("t.log")?;
    defer discard kv_close(log);
    apply(log, Setup::Full)?;
    check kv_put(log, "extra", 1) is Err(Full);
    check kv_get(log, "0") == Ok(0);
}
```

```
// D. A property is a Bool function with an `any` row; the regression is the row below it.
examples roundtrips {
    any in 0..9223372036854775807  => true;
    0 => true;  1 => true;  127 => true;  128 => true;  16383 => true;  16384 => true;
    9223372036854775807 => true;
    34359738368 => true;      // promoted 2026-10-12 from the `any` row, seed 0x3f21: continuation bit on the 5th group
}

fn truncated_is_short(n: Int, cut: Int): Bool {
    var w = io_w_new(10);
    vu_put(w, n);
    if cut >= bytes_len(w) { return true; }
    let head = bd_sub(w, 0, cut);
    vu_get(head, 0) is Err(Short)
}
examples truncated_is_short {
    (any in 0..9223372036854775807, any in 0..9) => true;
    (300, 1) => true;
    (0, 0)   => true;
}
examples vu_get { (bytes_new(0), 0) => Err(Short); }
```

Failures, which is the part to judge:

```
FAIL dur.cm:31  parse_dur examples
    "90m" => Ok(5400)
    parse_dur("90m") = Ok(540)
  replay: caiman test dur.cm:31

FAIL kv_test.cm:34  parse "k2 reads the newest value in every state"
    check kv_get(log, "k2") == want
          kv_get(log, "k2") = Ok(2)
          want              = Ok(9)
    row 4: setup = ReopenedOverwritten, want = Ok(9)
  replay: caiman test kv_test.cm "k2 reads the newest value in every state" --seed 1

FAIL kv_test.cm:92  "writes after recovering from an unsynced cut survive the next cut"
    check kv_count(r2) == before + 1
          kv_count(r2) = 1
          before       = 1
  sim since kv_test.cm:88 (last passing check):
    fault: unsynced write 3 torn to 5 bytes
    disk: open t.log, 2 records valid, 1 skipped
  replay: caiman test kv_test.cm "writes after recovering from an unsynced cut survive the next cut" --seed 7

FAIL varint.cm:14  roundtrips examples, row: any (draw 137 of 200, shrunk in 9 steps)
    34359738368 => true;
    roundtrips(34359738368) = false
      vu_get(w, 0) = Err(TooLong)
  promote: caiman test varint.cm:14 --promote     (appends the row above)
  replay:  caiman test varint.cm:14 --seed 0x3f21
```

Lane 359 (B-721): a row `=> panics "deadlock"` passes, on both engines, exactly when the run halted with the runtime's message `deadlock: every unfinished riverflow is blocked` (the text after `panics` must be contained in it); a bare `panics` row, or other text, does not pass on a deadlock, and a `test` block that deadlocks fails with that message as its reason. No new word, clause or code.

### 5.2 Grammar and calculus (three rules, about 230 words)

```
TestItem   = "test" , StrLit , Block ;
CheckStmt  = "check" , Expr , ";" ;
Examples   = "examples" , Ident , "{" , { Example } , "}" ;
Example    = ( Cell | "(" , Cell , { "," , Cell } , ")" ) , "=>" , Expected , ";" ;
Cell       = Expr | "any" , [ "in" , Expr , ".." , Expr ] ;
Expected   = Expr | "is" , Pattern | "panics" , [ StrLit ] ;
```

**R-TST-1 Test items.** `test` and `examples` items exist only under `caiman test` and are absent from every other build; they see package-private names, are never exposed and do not count toward W1501. A test's effects are inferred. In a test body `?` is allowed and an `Err` ends the unit as a failure carrying the error; a stop (panic) ends it as a failure. Resource rules (E0107) apply unchanged; `defer` (70.1) is how a test closes on every path.

**R-TST-2 check.** `check e;` requires `e: Bool`; `e` is evaluated once, left to right, each sub-expression bound once (let-insertion) so the report can print it; a false value records a failure and execution continues; the unit fails if any check failed. `check` performs no effect of its own.

**R-TST-3 examples.** `examples f { cells => want; }` requires `f` in scope; the cells are checked against `f`'s parameter types in order and `want` against its return type, and in both a bare `UpperIdent` resolves against that type as R-MAT-5 does for patterns. Each example is a unit named by its file and line. The unit calls `f` with the cells bound to fresh names, evaluated left to right, and passes iff the result `==` `want`, or matches the pattern after `is`, or the call stops with a message containing the text after `panics`. A cell `any [in lo..hi]` draws from the generator the compiler derives for the parameter type (a range refines integers); an example with `any` cells runs N draws under the runner's seed and reports the first failing draw after shrinking, as a concrete example.

### 5.3 Runner machinery (minimal)

- `caiman test [path[:line]] ["name"] [--seed N] [--seeds a..b] [--engine interp|c|both] [--sanitize] [--promote] [-j N] [--watch]`. Default both engines; differential failure on any divergence of stdout, exit status and prints.
- Units: one binary per file in C, `argv` selects the unit, the runner forks `-j` at a time, each in a fresh temporary directory; in the interpreter, a fresh `Interp` and `SimConfig(seed)` per unit. Units with `Spawn` or `Suspend` run `--seeds 1..8` in the gate.
- Output: human lines as in 5.1 plus JSON lines (`unit`, `file`, `line`, `name`, `verdict`, `engine`, `seed`, `reached`) for lane 040; `examples f` attributes to `f` statically.
- `--leaks` (implemented, lane 144 R4): a C unit with live allocations at exit fails; a row that expects `=> panics` is not counted (lane 329, DECISIONS 117.329), because the trap path frees nothing, so a leak before an expected panic is invisible too; rows that return normally still count.
- Compile-fail tests: files under `tests/compile/` with the existing `// expect: compile E1413` header plus caret lines (`//      ^ E1413`) checked against the real diagnostics in both engines. No language form.
- Std mutation record (lane 367, DECISIONS 117.367): `tools/std_mutate.py` seeds up to six one-line mutants per std piece and runs the programs of `prototype/tests/std` that call it; `--files A,B` limits a run to named files and merges into `prototype/tests/std_mutations.json`, and a piece no program calls is printed as `untested:` and gets no entry (a missing test, not a survivor). Each survivor is recorded with `survived_at` (line, stripped source text, label), so a citation is checked by text, not by a line number that moves. A survivor shown equivalent goes in the sidecar `prototype/tests/std_mutations_equiv.json` (piece id, original line text, label, and a `why` that names the inputs on which the two lines agree); the tool moves it to `equivalent` and it stops counting as a survivor, while `mutants`, `killed` and `invalid` keep their meaning for `core_map.py` and `matrix_gen.py`. `std_mutate.py --check-lines --files A,B` runs no mutant: it exits 1 on a citation whose text is no longer at its line, a sidecar entry that matches no mutant, a record without `survived_at`, or a tested piece with no entry. The tool sees only `prototype/tests/std`, not the runner files of `prototype/tests/testing/std`.
- `std/testing.cm`: `seed()`, `tg_new`, `tg_int`, `tg_bytes` (the hand-loop generator), and `forall_*` when closures land. Sim intrinsics: the four in section 2, each a switch on `SimConfig`.

### 5.4 Lane plan (revises 103.31)

| lane | content | depends on |
|---|---|---|
| 039 test runner core | `test`, `check` with capture and row context, `examples` without `any`, `panics`, resolution in cells, both engines, per-unit isolation, `file:line` and name filters, replay line, JSON lines, file-level compile-fail with carets, gate hook; convert 30 `rule_tests.rs` cases and the std16 `bd_*` tables; first table written is the Shape example of the first pass's section 5 | 037 merged |
| 040 matrix from tests | unchanged; attribution of `examples f` is static | 039 |
| 041 plain-code support | language: `defer`, list literals of tuples and `for` over them (70.1 and the grammar; owned by the language roadmap, listed here because candidate 0 needs them); runner: sim intrinsics, trace since the last passing check, `--seeds` sweep in the gate; convert `sim_tests.rs` | 039 |
| 042 generated rows | `any` cells, derived generators for the closed data model, integrated shrinking, `--promote`; `std/testing.cm` generators | 039; not lane 035 (no trait in v1) |
| 043 speed and guards | reach records, affected-only, `--watch`, arm coverage, mutation operators in the compiler, `bench` | 040, 041 |

Lane 039's text changes: drop `require`, `cases` tables, the `name` column, `Outcome` columns, `test compile_fail`; add `check`'s continue semantics and row context, `examples`, `file:line`. Lane 040 unchanged. Lanes 041 to 043 are not yet written; write them from this table. The runner stays the S1 self-hosting candidate (91.1) and lane 039 stays in Rust.

### 5.5 The guide paragraph (the simplicity test)

> A test is a block: `test "name" { ... }`. Inside it, `check e;` records a failure when `e` is false and keeps going; `?` is allowed and an error fails the test. A table is a list of tuples in a `for`; when a check fails inside the loop, the message prints the row's values. Setup is a function; close resources with `defer`. Under a function, `examples f { in => out; }` is a table with no header that is also the function's documentation; each line runs on its own and is named by its line; `=> panics "text"` expects a stop, `=> is Pattern` matches. Write `any` as an input to have values generated; a failing generated line is printed ready to paste, and `caiman test file.cm:line --promote` pastes it for you.

### 5.6 Cuts

From the first pass: `require`; `cases` tables and pipes; the `name` column; `Outcome` as a user-facing column (kept internal for `panics`); `fixture fn`, `teardown`, scopes, cased fixtures, injection by type; `scenario`, `step`, `checkpoint`, `branch`; `for any` syntax; `test compile_fail` and `test lint` blocks; `expect snapshot` and `--accept` (BACKLOG; returns if the broker's output tests need it); separate doctests; `@sim` attributes; user generators (return with lane 035 and a demand); handler syntax in tests (waits for 70.8); mocks, BDD text, pairwise, contract tests, coverage-guided fuzzing. From candidate iii: `test fn` with defaults and `branch`. Returns if measured: `branch`, if the blind round shows authors copying prefixes of more than eight lines three or more times; per-row units for `for` tables, never (that is what `examples` is for).

## 6. Open questions and measures

Open: (a) `check` inside a `for` prints the loop bindings; nested loops print all of them; a check outside any loop prints only sub-expressions. (b) `examples` on a function with a `var` or `unique` parameter: the cell must build the value (a call), and the unit owns it; closing is the function's job via `defer`, as in `get_after`. (c) `any` for `Str` and `Bytes`: ASCII and short buffers by default; a length range (`any in 0..4096` on `Bytes`) is decided in lane 042. (d) The cell resolution rule overlaps lane 037's E1412 wording; one sentence there. (e) Whether the runner's per-unit temporary directory is enough for `--real` runs in C, or `sim_reset` needs a real-disk twin.

Measures, bars set before the run: (1) blind-author round with the testing task; bar 4 of 6 complete both tasks with at most one fix round, and no author writes a `PASS`/`FAIL` program or a name column by hand. (2) Failure-message rating: 15 of 20 located from the message alone. (3) std16 `bd_*` tables: under 0.6 of today's lines as tuple loops, under 0.4 as `examples`. (4) Rule `unit` empties from 236 to under 60 after lane 040. (5) Affected-only run under 90 s; one `examples` row under 2 s in the interpreter on the loaded laptop, the number that decides whether people replay. (6) Prefix repetition in scenario tests across the broker suite after lane 041: the count of identical eight-line-plus prefixes repeated three or more times is the trigger for `branch`.
