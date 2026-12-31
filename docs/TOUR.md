# A tour of the language (current prototype syntax)

Status: current
Area: user-facing
Covers: tools/check_tour.sh, docs/tour_expected, prototype/src/parser.rs, prototype/src/checker.rs, prototype/src/types.rs, prototype/src/interp.rs, prototype/tests/programs/rule_tests_mat_2_ok_all_variants_no_wild.cm, docs/spec/CORE_CALCULUS.md

**Status:** prototype. The syntax shown is what the interpreter accepts today. A different surface syntax is proposed in `docs/spec/SYNTAX.md` and is not implemented. Ten short sections, each with a runnable program and its recorded output.

Run the whole tour: `tools/check_tour.sh` (builds `prototype/target/release/caiman-proto` if needed, runs the ten programs and compares stdout and stderr, together, with `docs/tour_expected/NN.out`). Run one program by hand from the repository root:

```
prototype/target/release/caiman-proto [flags] <file.cm>
```
Every program below lives in the repository; the heading shows its path. Traces start with `step N: riverflow K ...` lines: that is the interpreter's deterministic scheduler log, not program output.

Map of rules to files: `docs/SPEC_MAP.md`. Known gaps: `prototype/NOT_IMPLEMENTED.md`.

## 1. Enums and exhaustive `match`

A program is a set of functions; `main` is the entry point and `print` writes through the trace. `match` must cover every variant of an enum, so a `_` arm is only needed when something is left out (rule R-MAT-2). Leave an arm out and the checker rejects the program.

Program: `prototype/tests/programs/rule_tests_mat_2_ok_all_variants_no_wild.cm`. Specified in `docs/spec/CORE_CALCULUS.md` section 14b.

```
// R-MAT-2: every variant has an arm, so no `_` is needed.
enum Light { Red, Amber, Green }
fn next(l: Light): Light {
    match l {
        Light::Red => Light::Green,
        Light::Amber => Light::Red,
        Light::Green => Light::Amber,
    }
}
pub fn main() {
    let a = next(Light::Red);
    match a {
        Light::Red => print("red"),
        Light::Amber => print("amber"),
        Light::Green => print("green"),
    }
}
```

Command and recorded output (`docs/tour_expected/01.out`):

```
$ prototype/target/release/caiman-proto prototype/tests/programs/rule_tests_mat_2_ok_all_variants_no_wild.cm
note: inferred effects of private `next`: []
step 1: riverflow 0 runs
step 2: riverflow 0 prints: green
step 3: riverflow 0 finishes
```

## 2. Integers have widths, and overflow is a panic

`Int8` to `Int64` and `UInt8` to `UInt64` have fixed ranges. Arithmetic that leaves the range fails the riverflow with `integer overflow` and a nonzero exit status; it never wraps silently (DECISIONS 22.2). The first two prints succeed, the third fails.

Program: `prototype/tests/programs/width_int8_add_overflow.cm`. Specified in `docs/spec/CORE_CALCULUS.md` section 14e; tests `tests/programs/width_*`.

```
// Int8: 127 is the largest value; 127 + 1 leaves the type's range and panics (DECISIONS.md 22.2).
fn add(a: Int8, b: Int8): Int8 {
    a + b
}
pub fn main() {
    print(add(100, 27));
    print(add(-128, 0));
    print(add(127, 1))
}
```

Command and recorded output (`docs/tour_expected/02.out`):

```
$ prototype/target/release/caiman-proto prototype/tests/programs/width_int8_add_overflow.cm
note: inferred effects of private `add`: []
step 1: riverflow 0 runs
step 2: riverflow 0 prints: 127
step 3: riverflow 0 prints: -128
step 4: riverflow 0 fails: integer overflow
error: runtime error in `main`: integer overflow
```

## 3. `Result` and `?`

Fallible functions return `Result[E, T]`. `?` returns early with the `Err`. A `Result` that is ignored is a compile error (must-use, section 5). The note lines are the checker reporting the effects it inferred for private functions (none here).

Program: `prototype/examples/result_try.cm`. Specified in `docs/spec/CORE_CALCULUS.md` section 5; `docs/spec/ERROR_CODES.md` E05xx.

```
// Result with `?`: an Err from the first call returns early from next_port.

fn parse_port(s: Str): Result[Str, Int] {
    if s == "8080" { Ok(8080) } else { Err("bad port") }
}

fn next_port(s: Str): Result[Str, Int] {
    let p = parse_port(s)?;
    print("parsed", p);
    Ok(p + 1)
}

pub fn main() {
    print(next_port("9"));
    print(next_port("8080"));
}

impl Error for Str { code: "E_PORT", retryable: false, personal: false }
```

Command and recorded output (`docs/tour_expected/03.out`):

```
$ prototype/target/release/caiman-proto prototype/examples/result_try.cm
note: inferred effects of private `next_port`: []
note: inferred effects of private `parse_port`: []
step 1: riverflow 0 runs
step 2: riverflow 0 prints: Err(bad port)
step 3: riverflow 0 prints: parsed 8080
step 4: riverflow 0 prints: Ok(8081)
step 5: riverflow 0 finishes
```

## 4. Effects: what a function may do is in its signature

`fetch` calls the network but does not declare `with Net`, so the checker rejects the program with error E0301 and says how to fix it. This is the one example in the tour that is rejected at compile time, so the program never runs. (The interpreter prints the diagnostic and exits with status 0; do not rely on the status in scripts.)

Program: `prototype/examples/undeclared_net.cm`. Specified in `docs/spec/CORE_CALCULUS.md` section 3; `docs/spec/ERROR_CODES.md` E0301.

```
// Must fail with error[E0301]: `fetch` calls net_call but declares no Net effect.
pub fn fetch(addr: Str): Result[Str, Str] {
    net_call(addr)
}

pub fn main() with Net {
    print(fetch("example"))
}
```

Command and recorded output (`docs/tour_expected/04.out`):

```
$ prototype/target/release/caiman-proto prototype/examples/undeclared_net.cm
error[E0301]: function `fetch` uses effect `Net` it did not declare (via `net_call`) at line 3
help: add `with Net` to `fetch` or move the call out of it
```

## 5. Riverflows and channels

A riverflow is a lightweight task (stackless). `spawn` starts one; channels carry values between them with a capacity and a full-policy (`Block` here). The trace lists every scheduling step; the default scheduler is deterministic round-robin, so the output is identical on every run.

Program: `prototype/examples/producer_consumer.cm`. Specified in `docs/spec/CORE_CALCULUS.md` sections 11, 12.

```
// Two riverflows over a bounded channel of capacity 1.
// The producer sends 1, 2, 3; the consumer receives them and reports to main.

fn producer(out: Channel[Int]) with Suspend {
    discard send(out, 1);
    discard send(out, 2);
    discard send(out, 3);
    print("producer: done")
}

fn consumer(input: Channel[Int], done: Channel[Int]) with Suspend {
    let a = recv(input);
    print("consumer got", a);
    let b = recv(input);
    print("consumer got", b);
    let c = recv(input);
    print("consumer got", c);
    discard send(done, c);
}

pub fn main() with Spawn, Suspend {
    let ch = channel(1, Block);
    let done = channel(1, Block);
    spawn producer(ch);
    spawn consumer(ch, done);
    let finished = recv(done);
    print("main: consumer finished with", finished);
}
```

Command and recorded output (`docs/tour_expected/05.out`):

```
$ prototype/target/release/caiman-proto prototype/examples/producer_consumer.cm
step 1: riverflow 0 runs
step 2: riverflow 0 spawns riverflow 1 (producer)
step 3: riverflow 0 spawns riverflow 2 (consumer)
step 4: riverflow 0 blocks on recv from channel 1
step 5: riverflow 1 runs
step 6: riverflow 1 blocks on send to channel 0
step 7: riverflow 2 runs
step 8: riverflow 2 prints: consumer got 1
step 9: riverflow 2 blocks on recv from channel 0
step 10: riverflow 1 runs
step 11: riverflow 1 blocks on send to channel 0
step 12: riverflow 2 runs
step 13: riverflow 2 prints: consumer got 2
step 14: riverflow 2 blocks on recv from channel 0
step 15: riverflow 1 runs
step 16: riverflow 1 prints: producer: done
step 17: riverflow 1 finishes
step 18: riverflow 2 runs
step 19: riverflow 2 prints: consumer got 3
step 20: riverflow 2 finishes
step 21: riverflow 0 runs
step 22: riverflow 0 prints: main: consumer finished with 3
step 23: riverflow 0 finishes
```

## 6. Bytes buffers

`Bytes` is a fixed-size byte buffer with big-endian accessors for the widths the Kafka wire format needs. `unique` marks a value with a single owner that can be mutated in place and passed along.

Program: `prototype/tests/programs/bytes_2_ok_big_endian_round_trip.cm`. Specified in `docs/spec/CORE_CALCULUS.md` section 14c; `docs/spec/STD_BUILTINS.md`.

```
// The big-endian accessors round-trip negative and positive values of each width.
fn pack(b: unique Bytes): unique Bytes {
    bytes_put_i16(b, 0, -2);
    bytes_put_i32(b, 2, -70000);
    bytes_put_i64(b, 6, -9000000000);
    bytes_put_i16(b, 14, 258);
    b
}
pub fn main() {
    let b = pack(bytes_new(16));
    print(bytes_get_i16(b, 0), bytes_get_i32(b, 2), bytes_get_i64(b, 6), bytes_get_i16(b, 14));
    print(bytes_get(b, 14), bytes_get(b, 15), bytes_get(b, 0), bytes_get(b, 1));
    print(bytes_len(b));
}
```

Command and recorded output (`docs/tour_expected/06.out`):

```
$ prototype/target/release/caiman-proto prototype/tests/programs/bytes_2_ok_big_endian_round_trip.cm
note: inferred effects of private `pack`: []
step 1: riverflow 0 runs
step 2: riverflow 0 prints: -2 -70000 -9000000000 258
step 3: riverflow 0 prints: 1 2 255 254
step 4: riverflow 0 prints: 16
step 5: riverflow 0 finishes
```

## 7. Ownership: sending moves the value

`send` moves the buffer into the channel; after it, the sender can no longer use `b` (using it is error E0102, use after move). The receiver gets the same bytes. This is checked at compile time.

Program: `prototype/tests/programs/bytes_9_ok_send_moves_the_buffer.cm`. Specified in `docs/spec/CORE_CALCULUS.md` section 1; `docs/spec/ERROR_CODES.md` E0102.

```
// R-BYT-6: a Bytes buffer moves across a channel like a unique value; the receiver gets the same bytes.
pub fn main() with Suspend {
    let ch = channel(2, Block);
    let b = bytes_from_str("abc");
    discard send(ch, b);
    let got = recv(ch);
    print(bytes_len(got), bytes_get(got, 2));
}
```

Command and recorded output (`docs/tour_expected/07.out`):

```
$ prototype/target/release/caiman-proto prototype/tests/programs/bytes_9_ok_send_moves_the_buffer.cm
step 1: riverflow 0 runs
step 2: riverflow 0 prints: 3 99
step 3: riverflow 0 finishes
```

## 8. Arenas with a budget

An `arena` block allocates from a region freed at the block's end, and may declare a byte budget. Going one byte over stops the riverflow with a message that names the budget, what was used and what was attempted, and says what to change. The exit status is 1.

Program: `prototype/tests/programs/arena_budget_3_run_one_byte_over.cm`. Specified in `docs/spec/CORE_CALCULUS.md` section 2; tests `tests/programs/arena_budget_*`.

```
// The same program as arena_budget_2 with a cap of 79: the Node (48) fits, the buffer (32) crosses the cap.
struct Node { x: Int, label: Str }
pub fn main() {
    arena a budget 79 {
        let n = Node.new_in(a, x: 4, label: "abc");
        print(n.x);
        let b = bytes_new_in(a, 10);
        print(bytes_len(b));
    }
    print("not reached");
}
```

Command and recorded output (`docs/tour_expected/08.out`):

```
$ prototype/target/release/caiman-proto prototype/tests/programs/arena_budget_3_run_one_byte_over.cm
step 1: riverflow 0 runs
step 2: riverflow 0 prints: 4
step 3: riverflow 0 fails: arena budget exceeded (budget 79 bytes, used 48, attempted 32 bytes)
help: raise the budget to at least 80 bytes, or allocate less
error: runtime error in `main`: arena budget exceeded (budget 79 bytes, used 48, attempted 32 bytes)
help: raise the budget to at least 80 bytes, or allocate less
```

## 9. Simulated disk and durability

`Disk` is an effect like `Net`. In the interpreter the disk is simulated: a write is unsynced until `disk_sync`, and the trace shows what would be durable at each point. Seeds and flags (`--torn`, `--loss`) choose where a crash falls in other runs.

Program: `prototype/examples/disk_write.cm`. Specified in `docs/design/FAILURE_MODEL.md`; `docs/spec/CORE_CALCULUS.md` section 3.

```
// Seeded disk scenario (N4). Record 1 is synced before the crash, so it always survives.
// Records 2 and 3 are unsynced; the seed decides when the power is cut and whether each survives.
pub fn main() with Disk {
    disk_write(1);
    disk_sync();
    disk_write(2);
    disk_write(3);
    print("main: wrote three records")
}
```

Command and recorded output (`docs/tour_expected/09.out`):

```
$ prototype/target/release/caiman-proto prototype/examples/disk_write.cm
step 1: riverflow 0 runs
step 2: riverflow 0 writes 1 to disk (unsynced)
step 3: riverflow 0 syncs the disk: durable [1]
step 4: riverflow 0 writes 2 to disk (unsynced)
step 5: riverflow 0 writes 3 to disk (unsynced)
step 6: riverflow 0 prints: main: wrote three records
step 7: riverflow 0 finishes
```

## 10. A seeded scheduler finds order bugs

This test expects worker 1 to report first. With the default scheduler it passes; with `--seed 1` the scheduler picks a different but reproducible order and the test fails. In the L-experiment 98 of 200 seeds failed (`docs/measurements/LANG_VALUE.md`). This works in the interpreter only; the C backend has no seed mode.

Program: `lang-value/class4_scheduling_dependent_test/faulty.cm`. Specified in `docs/measurements/LANG_VALUE.md`; `DECISIONS.md` 46.1.

```
// A two-worker test: it expects worker 1's report to arrive first. The result depends on the
// order the riverflows run in. The default run is round-robin; `--seed N` draws the order.
fn worker(id: Int, out: Channel[Int]) with Suspend {
    discard send(out, id);
}

pub fn main() with Spawn, Suspend {
    let ch = channel(2, Block);
    spawn worker(1, ch.clone());
    spawn worker(2, ch.clone());
    let first = recv(ch);
    let second = recv(ch);
    if first != 1 {
        print("FAIL: expected worker 1 first, got", first, "then", second);
        exit(1);
    }
    print("PASS: worker 1 first");
}
```

Command and recorded output (`docs/tour_expected/10.out`):

```
$ prototype/target/release/caiman-proto --seed 1 lang-value/class4_scheduling_dependent_test/faulty.cm
step 1: riverflow 0 runs
step 2: riverflow 0 spawns riverflow 1 (worker)
step 3: riverflow 0 spawns riverflow 2 (worker)
step 4: riverflow 0 blocks on recv from channel 0
step 5: riverflow 2 runs
step 6: riverflow 2 finishes
step 7: riverflow 0 runs
step 8: riverflow 0 blocks on recv from channel 0
step 9: riverflow 1 runs
step 10: riverflow 1 finishes
step 11: riverflow 0 runs
step 12: riverflow 0 prints: FAIL: expected worker 1 first, got 2 then 1
step 13: riverflow 0 exits with status 1
trace-hash: 9c3367370ee12dd8
```

## What the tour leaves out
Generics, traits, closures and iterators are not implemented. Modules and packages exist only as visibility rules (R-VIS). Foreign calls, a standard library beyond the built-ins, and a formatter are not built. See `prototype/NOT_IMPLEMENTED.md` for the full list.
