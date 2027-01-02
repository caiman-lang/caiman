# Deterministic seed incident replay

Status: current
Area: operations
Covers: prototype/src/lib.rs, prototype/src/interp.rs, docs/recipes/020-deterministic-seed-simulation.md, lang-value/class4_scheduling_dependent_test/faulty.cm

Reproduce a scheduling or fault incident from the seed that produced it. With `--seed N` the interpreter runs a deterministic simulation: the schedule, the message delays, the clock skew and the faults all come from one generator, so the same seed on the same program prints the same step trace and the same `trace-hash`.

## When to use

- An incident involved riverflows, channels, timeouts or a crash, and the report holds a seed.
- A test is suspected of depending on scheduler tie-breaking.
- A drain, a rotation or a failover must be rehearsed without touching production.

## Preconditions

- The program revision is known: a replay is only meaningful on the same source.
- The seed is known. Without a seed the interpreter schedules in its normal order and there is nothing to replay.
- The incident's flags are known: `--loss`, `--max-delay`, `--max-skew`, `--torn` and `--test-clock` all change the trace.

## Steps

### 1. Keep the incident program small and deterministic

<!-- caiman-check: run $PROTO $PROG -->
```caiman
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

pub fn main() with Spawn, Suspend {
    print("run", run_once());
}
```

Each worker answers on its own channel, so the result does not depend on which worker the scheduler runs first. `docs/recipes/020-deterministic-seed-simulation.md` shows the variant that shares one channel and fails under `--seed 1`.

### 2. Replay the incident

```bash
prototype/target/release/caiman-proto --seed 7 src/main.cm
caiman sim --seed 7 src/main.cm
```

Both print a step trace and a final hash:

```text
step 1: riverflow 0 runs
step 2: riverflow 0 spawns riverflow 1 (worker)
step 3: riverflow 0 spawns riverflow 2 (worker)
step 4: riverflow 0 blocks on recv from channel 0
step 5: riverflow 2 runs
step 6: riverflow 2 yields
step 7: riverflow 1 runs
step 8: riverflow 1 yields
step 9: riverflow 2 runs
step 10: fault: riverflow 2 message to channel 1 delayed 1 tick(s)
step 11: riverflow 2 finishes
step 12: riverflow 1 runs
step 13: riverflow 1 finishes
step 14: riverflow 0 runs
step 15: riverflow 0 prints: run 12
step 16: riverflow 0 finishes
trace-hash: e79714d3071973e6
```

Run it twice with the same seed: the trace and the hash are identical. Change the seed and the trace changes (`--seed 8` gives a different hash) while the program still prints `run 12`, because the ordering no longer decides the result.

### 3. Add the fault knobs the incident had

```bash
caiman sim --seed 7 --loss 500 --max-delay 3 --max-skew 2 --torn src/main.cm
```

- `--loss P` drops each message with a chance of `P` per mille; it is an integer, and `0.5` is refused with `--loss expects per mille`.
- `--max-delay K` makes a message visible to its receiver after 0 to `K` logical ticks.
- `--max-skew S` offsets each riverflow's `now()` by a value in `-S..=S`.
- `--torn` lets a surviving unsynced write be torn at a crash, so only a prefix persists.
- `--test-clock` makes the clock logical, so a timeout fires at the same step in every run.
- `--loss`, `--max-delay`, `--max-skew` and `--torn` require `--seed`; `caiman sim` requires `--seed` always. The defaults of a seeded run are no loss, `max_delay` 2 and `max_skew` 3.

### 4. Turn the replay into a test

<!-- caiman-check: run $CAIMAN test $PROG --seed 1 -->
```caiman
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

```bash
caiman test src/main.cm --seed 1
```

The runner executes the unit on both engines and prints one result line with the resource record, for example `test result: ok. 1 passed; 0 failed; 0 todo; 0 errors; 0 engine diffs; 1 units, engines interp+c (cc -O0), 16 allocs (C)`.

### 5. Rehearse a drain under a seed

`drain_sim_schedule(DrainSignal::SigTerm, at_tick)` schedules the signal of runbook 001 at a logical tick, so a drain can be replayed the same way.

## Verify

- Two runs with the same seed and the same flags print the same trace and the same `trace-hash`.
- The trace of the incident shows the fault you are looking for: a `fault:` line, a `blocks on` line, or a `clock advances` line.
- The seeded test passes on both engines with `0 engine diffs`.
- A different seed that still prints the same result shows the program no longer depends on tie-breaking.

## Rollback

- Nothing in production changes: a replay is a read-only run of a program.
- If a seeded test turns out to encode a schedule rather than a requirement, delete it and keep the seed in the incident record. A test that only passes under one seed is a decision, not a check.

## Not on this version

- No recorded trace file format: the evidence is the text trace and its hash, plus the program revision and the flags.
- No `--replay <file>` option, and the stats record (`caiman-stats/1`) carries no seed.
- The seed is a run-time flag; `caiman build` does not record it in the binary.
- Fault injection covers message delay, message loss, clock skew and torn writes; it does not inject disk or network faults.

## See also

- [Deterministic seed simulation](../recipes/020-deterministic-seed-simulation.md)
- [Language guide](../spec/LANGUAGE_GUIDE.md)
