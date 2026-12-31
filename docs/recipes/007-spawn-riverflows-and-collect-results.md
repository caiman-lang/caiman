# Spawn riverflows and collect their results

Status: current
Area: recipes
Covers: examples/recipes, tools/check_recipes.py

Tags: riverflows, spawn, channel, join
Goal: start several riverflows, collect one Int from each over a channel and join them
Guide: 9, 10, 11
Wrong: examples/recipes/007-spawn-riverflows-and-collect-results.wrong.cm

## Program

Make one results channel with `channel(3, Block)`, start three `part_sum` riverflows with `spawn`, each given its own end from `results.clone()`, then receive three values with `recv` and join the three handles. Only `main` prints, and only an Int goes on the channel.

Source: `examples/recipes/007-spawn-riverflows-and-collect-results.cm`
```
// Recipe 007: spawn riverflows and collect their results. Three riverflows each add up a range of numbers and send
// the one Int on a cloned end of a results channel; `main` receives three values, joins the three handles and
// prints the total. Only `main` prints, and only Int goes on the channel.

// Adds from..to (both included) and sends the sum. `with Suspend` because `send` can wait.
fn part_sum(from: Int, to: Int, out: Channel[Int]) with Suspend {
    var total = 0;
    var i = from;
    while i <= to {
        total = total + i;
        i = i + 1;
    }
    discard send(out, total);
}

pub fn main() with Spawn, Suspend {
    let results = channel(3, Block);
    let a = spawn part_sum(1, 10, results.clone());
    let b = spawn part_sum(11, 20, results.clone());
    let c = spawn part_sum(21, 30, results.clone());
    var total = 0;
    var got = 0;
    while got < 3 {
        total = total + recv(results);
        got = got + 1;
    }
    a.join();
    b.join();
    c.join();
    print("parts", got, "total", total);
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/007-spawn-riverflows-and-collect-results.expected`
```
parts 3 total 465
```

## Why it is safe

- Effects are in every signature: `part_sum` declares `with Suspend` because it sends, and `main` declares `with Spawn, Suspend` because it spawns, receives and joins.
- Each riverflow gets its own end (`results.clone()`), and the channel has room for all three values, so no `send` has to wait.
- The scheduler is deterministic round-robin, so the program prints the same line on every run.
- The sum is kept in a `var` that only `main` changes; the riverflows share nothing but the channel.

## Wrong attempt

Declaring only `with Suspend` on `main` leaves out `Spawn`, but `main` calls `spawn`:

Wrong source: `examples/recipes/007-spawn-riverflows-and-collect-results.wrong.cm`
```
// Recipe 007: spawn riverflows and collect their results. Three riverflows each add up a range of numbers and send
// the one Int on a cloned end of a results channel; `main` receives three values, joins the three handles and
// prints the total. Only `main` prints, and only Int goes on the channel.

// Adds from..to (both included) and sends the sum. `with Suspend` because `send` can wait.
fn part_sum(from: Int, to: Int, out: Channel[Int]) with Suspend {
    var total = 0;
    var i = from;
    while i <= to {
        total = total + i;
        i = i + 1;
    }
    discard send(out, total);
}

pub fn main() with Suspend {
    let results = channel(3, Block);
    let a = spawn part_sum(1, 10, results.clone());
    let b = spawn part_sum(11, 20, results.clone());
    let c = spawn part_sum(21, 30, results.clone());
    var total = 0;
    var got = 0;
    while got < 3 {
        total = total + recv(results);
        got = got + 1;
    }
    a.join();
    b.join();
    c.join();
    print("parts", got, "total", total);
}
```

The compiler stops with the same message on both engines:

Message: `examples/recipes/007-spawn-riverflows-and-collect-results.wrong.expected_err`
```
error[E0301]: function `main` uses effect `Spawn` it did not declare (via `spawn`) at line 18
help: add `with Spawn` to `main` or move the call out of it
```

## Fix

Declare both effects on `main`, so the `spawn` is allowed:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -13,7 +13,7 @@
     discard send(out, total);
 }
 
-pub fn main() with Suspend {
+pub fn main() with Spawn, Suspend {
     let results = channel(3, Block);
     let a = spawn part_sum(1, 10, results.clone());
     let b = spawn part_sum(11, 20, results.clone());
```

## See also

- [Effects](../spec/LANGUAGE_GUIDE.md) (guide section 9)
- [Riverflows (`spawn`)](../spec/LANGUAGE_GUIDE.md) (guide section 10)
- [Channels, producer/consumer, cancellation](../spec/LANGUAGE_GUIDE.md) (guide section 11)
