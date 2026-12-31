# Fan out chunks with bounded backpressure, arenas, rollback, and lag metrics

Status: current
Area: recipes
Covers: examples/recipes, tools/check_recipes.py

Tags: channels, backpressure, arena, resource, idempotent, obs
Goal: fan out keyed chunks over a bounded channel with per-chunk arenas, linear `on_unwind` rollback, `idempotent fn` safety, and `std.obs` lag counters
Guide: 6, 7, 9, 10, 11
Wrong: examples/recipes/021-distributed-fanout-backpressure.wrong.cm

## Program

Scatter 4 keyed chunks across two `fanout_worker` riverflows over a bounded `channel(2, Block)` with backpressure, allocate per-chunk scratch bytes in a lexical `arena`, guard each chunk with a linear `ChunkLease` (`with` + `on_unwind` rollback on `cancel`), and record lag, completions, and rollbacks with `std.obs`.

Source: `examples/recipes/021-distributed-fanout-backpressure.cm`
```
// Recipe 021: chunked scatter-gather over bounded `channel(..., Block)`, per-chunk lexical `arena`, linear
// `resource type` with `on_unwind` rollback, `idempotent fn` keyed chunks, and `std.obs` lag counters.
import std.obs;

struct IdempotencyKey { req_id: Int, chunk_id: Int }

enum ChunkErr { Failed }
impl Error for ChunkErr { code: "E_CHUNK", retryable: true, personal: false }

resource type ChunkLease closes ChunkErr {
    chunk_id: Int,
    rb_ch: Channel[Int],
    on_unwind(self) deadline 50 {
        let ChunkLease { chunk_id, rb_ch } = self;
        discard send(rb_ch, chunk_id);
    }
}

fn acquire_lease(chunk_id: Int, rb_ch: Channel[Int]): Result[ChunkErr, ChunkLease] {
    if chunk_id <= 0 { Err(ChunkErr::Failed) } else { Ok(ChunkLease { chunk_id: chunk_id, rb_ch: rb_ch }) }
}

idempotent fn hash_chunk(key: IdempotencyKey): Int {
    arena scratch budget 128 {
        var buf = bytes_new_in(scratch, 8);
        bytes_put_be(buf, 0, 4, key.req_id * 10 + key.chunk_id);
        widen(bytes_get(buf, 3)) + key.chunk_id * 10
    }
}

idempotent fn process_chunk(key: IdempotencyKey): Result[ChunkErr, Int] {
    Ok(hash_chunk(key))
}

fn run_chunk_guarded(req_id: Int, cid: Int, rb_ch: Channel[Int]): Result[ChunkErr, Int] {
    with l = acquire_lease(cid, rb_ch)? {
        let key = IdempotencyKey { req_id: req_id, chunk_id: l.chunk_id };
        let v = process_chunk(key)?;
        Ok(v)
    }
}

fn fanout_worker(req_id: Int, jobs: Channel[Int], done: Channel[Int], rb_ch: Channel[Int]) with Suspend {
    var active = true;
    while active {
        let cid = recv(jobs);
        if cid < 0 {
            active = false;
        } else {
            match run_chunk_guarded(req_id, cid, rb_ch.clone()) {
                Ok(v) => { discard send(done, v); },
                Err(e) => { discard send(done, 0); },
            }
        }
    }
}

fn speculative_worker(cid: Int, ready: Channel[Int], gate: Channel[Int], rb_ch: Channel[Int]): Result[ChunkErr, Int] with Suspend {
    with l = acquire_lease(cid, rb_ch)? {
        discard send(ready, l.chunk_id);
        discard recv(gate);
        Ok(l.chunk_id)
    }
}

pub fn main() with Spawn, Suspend {
    var reg = obs_reg_new(4);
    let c_done = obs_counter(reg, "fanout_chunks_total");
    let c_rb = obs_counter(reg, "fanout_rollbacks_total");
    let g_lag = obs_gauge(reg, "fanout_queue_lag");

    let jobs = channel(2, Block);
    let done = channel(2, Block);
    let rb_ch = channel(2, Block);
    let gate = channel(1, Block);

    spawn fanout_worker(7, jobs.clone(), done.clone(), rb_ch.clone());
    spawn fanout_worker(7, jobs.clone(), done.clone(), rb_ch.clone());

    var in_flight = 0;
    var i = 1;
    while i <= 4 {
        discard send(jobs, i);
        in_flight = in_flight + 1;
        obs_set(reg, g_lag, in_flight);
        i = i + 1;
    }
    discard send(jobs, -1);
    discard send(jobs, -1);

    var total = 0;
    var k = 0;
    while k < 4 {
        total = total + recv(done);
        in_flight = in_flight - 1;
        obs_set(reg, g_lag, in_flight);
        obs_add(reg, c_done, 1);
        k = k + 1;
    }

    let spec = spawn speculative_worker(99, done.clone(), gate.clone(), rb_ch.clone());
    discard recv(done);
    cancel(spec);
    yield();
    let rolled_id = recv(rb_ch);
    obs_add(reg, c_rb, 1);

    print("sum", total, "chunks", obs_value(reg, c_done), "rollback", rolled_id, "rb_count", obs_value(reg, c_rb), "lag", obs_value(reg, g_lag));
}
```

Run with `$CAIMAN_PROTO` on both engines:

Output: `examples/recipes/021-distributed-fanout-backpressure.expected`
```
sum 390 chunks 4 rollback 99 rb_count 1 lag 0
```

## Why it is safe

- Bounded `channel(2, Block)` queues enforce backpressure between `main` and the fan-out workers so memory stays capped.
- `arena scratch budget 128` inside `hash_chunk` frees each chunk's scratch buffer on exit and returns only a plain `Int`.
- `with l = acquire_lease(cid, rb_ch)?` closes the linear `ChunkLease` on normal or `?` exit and runs `on_unwind(self)` rollback on `cancel(spec)`.
- `idempotent fn` ensures keyed chunk processing cannot call non-idempotent helpers (`E0408`), while `std.obs` tracks queue lag and completion/rollback counts.

## Wrong attempt

Calling a plain `fn hash_chunk(...)` without `idempotent` inside `idempotent fn process_chunk(...)` fails at compile time:

Wrong source: `examples/recipes/021-distributed-fanout-backpressure.wrong.cm`
```
// Recipe 021: chunked scatter-gather over bounded `channel(..., Block)`, per-chunk lexical `arena`, linear
// `resource type` with `on_unwind` rollback, `idempotent fn` keyed chunks, and `std.obs` lag counters.
import std.obs;

struct IdempotencyKey { req_id: Int, chunk_id: Int }

enum ChunkErr { Failed }
impl Error for ChunkErr { code: "E_CHUNK", retryable: true, personal: false }

resource type ChunkLease closes ChunkErr {
    chunk_id: Int,
    rb_ch: Channel[Int],
    on_unwind(self) deadline 50 {
        let ChunkLease { chunk_id, rb_ch } = self;
        discard send(rb_ch, chunk_id);
    }
}

fn acquire_lease(chunk_id: Int, rb_ch: Channel[Int]): Result[ChunkErr, ChunkLease] {
    if chunk_id <= 0 { Err(ChunkErr::Failed) } else { Ok(ChunkLease { chunk_id: chunk_id, rb_ch: rb_ch }) }
}

fn hash_chunk(key: IdempotencyKey): Int {
    arena scratch budget 128 {
        var buf = bytes_new_in(scratch, 8);
        bytes_put_be(buf, 0, 4, key.req_id * 10 + key.chunk_id);
        widen(bytes_get(buf, 3)) + key.chunk_id * 10
    }
}

idempotent fn process_chunk(key: IdempotencyKey): Result[ChunkErr, Int] {
    Ok(hash_chunk(key))
}

fn run_chunk_guarded(req_id: Int, cid: Int, rb_ch: Channel[Int]): Result[ChunkErr, Int] {
    with l = acquire_lease(cid, rb_ch)? {
        let key = IdempotencyKey { req_id: req_id, chunk_id: l.chunk_id };
        let v = process_chunk(key)?;
        Ok(v)
    }
}

fn fanout_worker(req_id: Int, jobs: Channel[Int], done: Channel[Int], rb_ch: Channel[Int]) with Suspend {
    var active = true;
    while active {
        let cid = recv(jobs);
        if cid < 0 {
            active = false;
        } else {
            match run_chunk_guarded(req_id, cid, rb_ch.clone()) {
                Ok(v) => { discard send(done, v); },
                Err(e) => { discard send(done, 0); },
            }
        }
    }
}

fn speculative_worker(cid: Int, ready: Channel[Int], gate: Channel[Int], rb_ch: Channel[Int]): Result[ChunkErr, Int] with Suspend {
    with l = acquire_lease(cid, rb_ch)? {
        discard send(ready, l.chunk_id);
        discard recv(gate);
        Ok(l.chunk_id)
    }
}

pub fn main() with Spawn, Suspend {
    var reg = obs_reg_new(4);
    let c_done = obs_counter(reg, "fanout_chunks_total");
    let c_rb = obs_counter(reg, "fanout_rollbacks_total");
    let g_lag = obs_gauge(reg, "fanout_queue_lag");

    let jobs = channel(2, Block);
    let done = channel(2, Block);
    let rb_ch = channel(2, Block);
    let gate = channel(1, Block);

    spawn fanout_worker(7, jobs.clone(), done.clone(), rb_ch.clone());
    spawn fanout_worker(7, jobs.clone(), done.clone(), rb_ch.clone());

    var in_flight = 0;
    var i = 1;
    while i <= 4 {
        discard send(jobs, i);
        in_flight = in_flight + 1;
        obs_set(reg, g_lag, in_flight);
        i = i + 1;
    }
    discard send(jobs, -1);
    discard send(jobs, -1);

    var total = 0;
    var k = 0;
    while k < 4 {
        total = total + recv(done);
        in_flight = in_flight - 1;
        obs_set(reg, g_lag, in_flight);
        obs_add(reg, c_done, 1);
        k = k + 1;
    }

    let spec = spawn speculative_worker(99, done.clone(), gate.clone(), rb_ch.clone());
    discard recv(done);
    cancel(spec);
    yield();
    let rolled_id = recv(rb_ch);
    obs_add(reg, c_rb, 1);

    print("sum", total, "chunks", obs_value(reg, c_done), "rollback", rolled_id, "rb_count", obs_value(reg, c_rb), "lag", obs_value(reg, g_lag));
}
```

The compiler prints the same message on both engines:

Message: `examples/recipes/021-distributed-fanout-backpressure.wrong.expected_err`
```
error[E0408]: idempotent fn `process_chunk` calls `hash_chunk`, which is not idempotent at line 32
```

## Fix

Mark `hash_chunk` with `idempotent fn` so `process_chunk` satisfies transitive idempotency:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -20,7 +20,7 @@
     if chunk_id <= 0 { Err(ChunkErr::Failed) } else { Ok(ChunkLease { chunk_id: chunk_id, rb_ch: rb_ch }) }
 }
 
-fn hash_chunk(key: IdempotencyKey): Int {
+idempotent fn hash_chunk(key: IdempotencyKey): Int {
     arena scratch budget 128 {
         var buf = bytes_new_in(scratch, 8);
         bytes_put_be(buf, 0, 4, key.req_id * 10 + key.chunk_id);
```

## See also

- [Result, `?` and errors](../spec/LANGUAGE_GUIDE.md) (guide section 6)
- [Ownership: move, borrow, var, unique, freeing](../spec/LANGUAGE_GUIDE.md) (guide section 7)
- [Effects](../spec/LANGUAGE_GUIDE.md) (guide section 9)
- [Riverflows (`spawn`)](../spec/LANGUAGE_GUIDE.md) (guide section 10)
- [Channels, producer/consumer, cancellation](../spec/LANGUAGE_GUIDE.md) (guide section 11)
- [Common compile errors](../spec/LANGUAGE_GUIDE.md) (guide section 17)
