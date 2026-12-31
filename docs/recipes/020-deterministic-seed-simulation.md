# Catch a channel ordering race with --seed 1

Status: current
Area: recipes
Covers: examples/recipes, tools/check_recipes.py

Tags: testing, seed, concurrency, channels, riverflows
Goal: expose a concurrent channel ordering race using `--seed 1` and fix it with separate reply channels
Guide: 10, 11, 16
Mode: test
Args: --seed 1
Wrong: examples/recipes/020-deterministic-seed-simulation.wrong.cm

## Program

Give each spawned `worker` its own dedicated `Channel[Int]` (`ch1` and `ch2`) so `recv(ch1) * 10 + recv(ch2)` always produces `12` regardless of scheduler tie-breaking under `--seed 1`.

Source: `examples/recipes/020-deterministic-seed-simulation.cm`
```
// Recipe 020: test concurrent riverflows under `--seed 1` and use separate reply channels so the result does not
// depend on scheduler tie-breaking.
fn worker(id: Int, reply: Channel[Int]) with Suspend {
    yield();
    discard send(reply, id);
}

fn run_once(): Int with Spawn, Suspend {
    let ch1 = channel(2, Block);
    let ch2 = channel(2, Block);
    spawn worker(1, ch1.clone());
    spawn worker(2, ch2);
    recv(ch1) * 10 + recv(ch2)
}

test "separate reply channels keep ordering deterministic under --seed 1" {
    check run_once() == 12;
}
```

Run with `caiman-proto test examples/recipes/020-deterministic-seed-simulation.cm --seed 1` (on both engines):

Output: `examples/recipes/020-deterministic-seed-simulation.expected`
```
test result: ok. 1 passed; 0 failed; 0 todo; 0 errors; 0 engine diffs; 1 units, engines interp+c (cc -O0), <time>, 16 allocs (C)
```

## Why it is safe

- Each worker writes to its own `Channel[Int]`, so `recv(ch1)` and `recv(ch2)` pair values by channel rather than arrival order.
- `check run_once() == 12;` runs deterministically on both `interp` and `c` with `--seed 1`, reporting `0 engine diffs`.
- `with Spawn, Suspend` makes concurrency visible on `run_once`, while `worker` declares `with Suspend`.

## Wrong attempt

Sharing one channel `ch1` between two yielding workers passes unseeded round-robin by luck (`12`), but deterministically fails under `--seed 1` (`run_once() = 21`):

Wrong source: `examples/recipes/020-deterministic-seed-simulation.wrong.cm`
```
// Recipe 020: test concurrent riverflows under `--seed 1` and use separate reply channels so the result does not
// depend on scheduler tie-breaking.
fn worker(id: Int, reply: Channel[Int]) with Suspend {
    yield();
    discard send(reply, id);
}

fn run_once(): Int with Spawn, Suspend {
    let ch1 = channel(2, Block);
    spawn worker(1, ch1.clone());
    spawn worker(2, ch1.clone());
    recv(ch1) * 10 + recv(ch1)
}

test "separate reply channels keep ordering deterministic under --seed 1" {
    check run_once() == 12;
}
```

Under `--seed 1`, both engines fail the `check` deterministically:

Message: `examples/recipes/020-deterministic-seed-simulation.wrong.expected_err`
```
FAIL <root>/examples/recipes/020-deterministic-seed-simulation.wrong.cm:15  separate reply channels keep ordering deterministic under --seed 1
    check run_once() == 12   (line 16)
      run_once() = 21
  replay: caiman test <root>/examples/recipes/020-deterministic-seed-simulation.wrong.cm:15 --seed 1
test result: FAILED. 0 passed; 1 failed; 0 todo; 0 errors; 0 engine diffs; 1 units, engines interp+c (cc -O0), <time>, 13 allocs (C)
```

## Fix

Give the second worker its own dedicated channel `ch2` and receive from `ch1` then `ch2`:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -7,9 +7,10 @@
 
 fn run_once(): Int with Spawn, Suspend {
     let ch1 = channel(2, Block);
+    let ch2 = channel(2, Block);
     spawn worker(1, ch1.clone());
-    spawn worker(2, ch1.clone());
-    recv(ch1) * 10 + recv(ch1)
+    spawn worker(2, ch2);
+    recv(ch1) * 10 + recv(ch2)
 }
 
 test "separate reply channels keep ordering deterministic under --seed 1" {
```

## See also

- [Riverflows (`spawn`)](../spec/LANGUAGE_GUIDE.md) (guide section 10)
- [Channels, producer/consumer, cancellation](../spec/LANGUAGE_GUIDE.md) (guide section 11)
- [Testing](../spec/LANGUAGE_GUIDE.md) (guide section 16)
