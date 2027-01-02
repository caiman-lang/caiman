# Three ways to check a result and one way to replay a lost message

Status: current
Area: verification
Covers: prototype/src/parser.rs, prototype/src/interp.rs, prototype/src/mir_cli.rs, prototype/tests/mir_diff.rs, prototype/tests/diff_c_mir.rs, prototype/tests/select_diff.rs

2027-01-01 · First edition · Supersedes nothing

Caiman v0.1.0-alpha.1 is pre-alpha and has yet to undergo an external security audit.

A result of `7` might mean a receiver got the right message. It might also mean
the receiver timed out and returned a fallback of `7`. To distinguish the two,
start with an independently known answer, compare engines, then deliberately
lose the message and inspect the execution trace.

## Count the words, then test the rules

Caiman's budget is `<= 35` reserved keywords. The `KEYWORDS` list in
`prototype/src/parser.rs` has 31 entries, including `match` and `select`.
The parser rejects these words where it expects an ordinary identifier.
`import` is a loader directive. `recv` is an operation that can appear in a
`select` arm. Neither consumes a slot in that list. The distinction matters
when reviewing a feature. A small list can still support complicated rules.

For example, this function must handle every way its input can be constructed,
even though `main` calls it with only one of them.

```cm compile_fail E1407
enum Reply { Idle, Score(Int) }

fn value(r: Reply): Int {
    match r {
        Reply::Idle => 0,
    }
}

pub fn main() {
    print(value(Reply::Idle));
}
```

`E1407` names the missing `Reply::Score` case. This is a front-end check.
Counting a rejection as agreement between execution engines would inflate the
coverage figure. No engine has executed a branch yet.

## Compare a program that takes both branches

Save the complete version as `score.cm`.

```cm
enum Reply { Idle, Score(Int) }

fn value(r: Reply): Int {
    match r {
        Reply::Idle => 0,
        Reply::Score(n) => n + 1,
    }
}

pub fn main() {
    print(value(Reply::Idle));
    print(value(Reply::Score(41)));
}
```

Run these commands with the SDK and the prototype binary on the command path.

```sh
caiman run score.cm
caiman-proto --run-mir score.cm
caiman run --c score.cm
```

All three should print `0` and `42` on successive lines and exit successfully.
The first command walks the abstract syntax tree (AST). The second executes
verified middle intermediate representation (MIR), where the variant choice
becomes explicit control flow. The third runs native code compiled from C11.
Here `interp == MIR == C11` means agreement on observable behavior for this
input. The independent arithmetic check catches a shared front-end mistake
even when the three outputs match.

To isolate a discrepancy further, run `caiman-proto --run-c --from-mir score.cm`.
If both MIR routes disagree with the AST on the same arm, inspect how that
arm was lowered. If the MIR executor agrees with the AST and only the MIR
emitter's binary differs, inspect the generated switch and payload read.
These are starting points for diagnosis. A compiler can share a bug across paths.

The regression suites separate the comparisons. `prototype/tests/mir_diff.rs`
compares the AST interpreter and MIR execution with and without optimization.
`prototype/tests/diff_c_mir.rs` compares the two C emitters on supported cases,
including scheduler traces and runtime allocation counters. Unsupported forms
are tracked separately. A refusal provides no evidence about native execution.

## Change one fault at a time

Save this receiver as `select.cm`. A channel of capacity one lets the same
riverflow send before it receives. A riverflow is a unit of work that can
suspend while waiting for an event.

```cm
pub fn main() with Suspend, Clock {
    let (tx, rx) = channel(1, Block);
    discard send(tx, 7);
    let out = select {
        value <- recv(rx) => value,
        after 10 => -1,
    };
    print(out);
}
```

```sh
caiman sim --seed 7 --loss 0 --max-delay 0 select.cm
caiman sim --seed 7 --loss 1000 --max-delay 0 select.cm
caiman-proto --run-mir --seed 7 --loss 1000 --max-delay 0 select.cm
```

`--loss` is measured in parts per thousand. The first run delivers the message
and prints `7`. With every message dropped, the trace shows a drop, a wait on
`select`, an advance to tick 10 and a print of `-1`. The last two commands
should agree on this trace, including the final `trace-hash`. A hash helps
locate differing runs. Keep the trace itself to find the first differing event.

Next set `--loss 0 --max-delay 3`. A message can become visible after zero to
three logical ticks, inclusive. Logical ticks control simulation order and
cannot establish a wall-clock latency. Keep the program, compiler version,
inputs, seed and all fault settings together. Changing a knob can change how
many random draws the simulator consumes, even at a fixed seed.

For a request with an inherited deadline, add a `ctx_done(c)` arm to observe
cancellation or expiry of its `Context`. A local `after` arm limits this wait,
while the context lets several riverflows respond to the same request ending.
The tests in `prototype/tests/select_diff.rs` exercise both ready-channel
choices and deadline arms. A reproducible seed is a regression case for one
schedule. Other schedules still need tests.
