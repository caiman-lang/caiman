# Pass numbers through a bounded channel and stop a riverflow

Status: current
Area: recipes
Covers: examples/recipes, tools/check_recipes.py

Tags: channels, backpressure, cancel, riverflows
Goal: send a stream of numbers from one riverflow to another through a bounded channel, end it with a stop value, and stop one that never ends
Guide: 11, 20
Wrong: examples/recipes/010-bounded-channel-and-cancel.wrong.cm

## Program

`channel(2, Block)` holds at most two values, so a fast producer waits in `send` until the consumer has taken one (backpressure). A channel has no close, so the producer ends the stream with a stop value (-1) and the consumer stops when it reads it; the sum goes back to `main` on a second channel. A riverflow that never ends is read three times and stopped with `cancel`. Only `main` prints.

Source: `examples/recipes/010-bounded-channel-and-cancel.cm`
```
// Recipe 010: a bounded channel between a producer and a consumer, a stop value and `cancel`. A channel of capacity 2
// makes a fast producer wait for the consumer. There is no channel close: "no more data" is a value (-1) and "stop
// now" is `cancel`. Only `main` prints.

// Sends 1 to `count` times ten, then the stop value. `send` answers a Result: `discard` says that is on purpose.
fn producer(out: Channel[Int], count: Int) with Suspend {
    var i = 1;
    while i <= count {
        discard send(out, i * 10);
        i = i + 1;
    }
    discard send(out, -1);
}

// Adds up what arrives until the stop value, then sends the sum on the reply channel.
fn consumer(input: Channel[Int], reply: Channel[Int]) with Suspend {
    var sum = 0;
    var running = true;
    while running {
        let v = recv(input);
        if v < 0 {
            running = false;
        } else {
            sum = sum + v;
        }
    }
    discard send(reply, sum);
}

// Never stops by itself: only `cancel` ends it.
fn endless(out: Channel[Int]) with Suspend {
    var n = 0;
    while true {
        discard send(out, n);
        n = n + 1;
    }
}

pub fn main() with Spawn, Suspend {
    let data = channel(2, Block);
    let reply = channel(1, Block);
    spawn producer(data.clone(), 5);
    spawn consumer(data, reply.clone());
    print("sum", recv(reply));

    let feed = channel(2, Block);
    let h = spawn endless(feed.clone());
    print("got", recv(feed), recv(feed), recv(feed));
    cancel(h);
    yield();
    print("endless producer cancelled");
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/010-bounded-channel-and-cancel.expected`
```
sum 150
got 0 1 2
endless producer cancelled
```

## Why it is safe

- A bounded channel makes a fast producer wait instead of filling memory; the stop value tells the consumer that no more data comes, because a channel cannot be closed.
- `send` answers a `Result`: every call is handled on purpose with `discard`, and an unused `Result` is a compile error.
- `with Suspend` is declared on each function that waits on a channel, and `with Spawn, Suspend` on `main`, so the effects are visible in the signatures.
- `cancel(h)` stops the endless producer, and `yield()` lets the scheduler end it before `main` prints its last line.

## Wrong attempt

Calling `send` as a plain statement ignores its `Result`, which says whether the value was taken:

Wrong source: `examples/recipes/010-bounded-channel-and-cancel.wrong.cm`
```
// Recipe 010: a bounded channel between a producer and a consumer, a stop value and `cancel`. A channel of capacity 2
// makes a fast producer wait for the consumer. There is no channel close: "no more data" is a value (-1) and "stop
// now" is `cancel`. Only `main` prints.

// Sends 1 to `count` times ten, then the stop value. `send` answers a Result: `discard` says that is on purpose.
fn producer(out: Channel[Int], count: Int) with Suspend {
    var i = 1;
    while i <= count {
        send(out, i * 10);
        i = i + 1;
    }
    discard send(out, -1);
}

// Adds up what arrives until the stop value, then sends the sum on the reply channel.
fn consumer(input: Channel[Int], reply: Channel[Int]) with Suspend {
    var sum = 0;
    var running = true;
    while running {
        let v = recv(input);
        if v < 0 {
            running = false;
        } else {
            sum = sum + v;
        }
    }
    discard send(reply, sum);
}

// Never stops by itself: only `cancel` ends it.
fn endless(out: Channel[Int]) with Suspend {
    var n = 0;
    while true {
        discard send(out, n);
        n = n + 1;
    }
}

pub fn main() with Spawn, Suspend {
    let data = channel(2, Block);
    let reply = channel(1, Block);
    spawn producer(data.clone(), 5);
    spawn consumer(data, reply.clone());
    print("sum", recv(reply));

    let feed = channel(2, Block);
    let h = spawn endless(feed.clone());
    print("got", recv(feed), recv(feed), recv(feed));
    cancel(h);
    yield();
    print("endless producer cancelled");
}
```

The compiler stops with the same message on both engines:

Message: `examples/recipes/010-bounded-channel-and-cancel.wrong.expected_err`
```
error[E0504]: unused Result; consume it with `?` or write `discard` at line 9
```

## Fix

Write `discard` before the call (or consume the `Result` with `?` in a function that returns one):

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -6,7 +6,7 @@
 fn producer(out: Channel[Int], count: Int) with Suspend {
     var i = 1;
     while i <= count {
-        send(out, i * 10);
+        discard send(out, i * 10);
         i = i + 1;
     }
     discard send(out, -1);
```

## See also

- [Channels, producer/consumer, cancellation](../spec/LANGUAGE_GUIDE.md) (guide section 11)
- [Idioms and small answers](../spec/LANGUAGE_GUIDE.md) (guide section 20)
