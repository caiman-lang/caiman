# Decide and evolve a ledger aggregate with pure std.cqrs functions

Status: current
Area: recipes
Covers: examples/recipes, std/cqrs/core.cm, tools/check_recipes.py

Tags: cqrs, ddd, events, effects, result
Goal: turn state and a command into events without touching the world, fold them into the aggregate, and queue the same decision as a POD record
Guide: 4, 6, 9, 17
Wrong: examples/recipes/036-pure-ddd-cqrs-decide-and-evolve.wrong.cm

## Program

Open an account, deposit at epoch 3, show that a deposit at an older epoch is refused, place a hold, capture part of it and transfer out, then show that a capture larger than the held amount is refused before any event exists. The last block writes one more decision straight into a POD batch with `ledger_decide_into` and reads the record back.

Measured with `CAIMAN_STATS=1` on the C engine at commit 74fc2032, the program takes 13 allocations as written versus 13 with one more `ledger_decide_into` into the same batch (the batch count goes from 1 to 2, so the extra call really writes a record); the interpreter prints no stats (unverified there).

Source: `examples/recipes/036-pure-ddd-cqrs-decide-and-evolve.cm`
```
// Recipe 036: decide and evolve a ledger aggregate with `std.cqrs`. `ledger_decide` turns state and a command into
// events without touching the world, `ledger_evolve` folds them, and `ledger_decide_into` writes the same decision
// into a POD batch for the event store. A stale fencing epoch and an over-large capture are refused as values.
import std.cqrs.core;

fn apply_all(state: var LedgerAccount, evs: Vec[LedgerEvent]) {
    var i = 0;
    while i < vec_len(evs) {
        ledger_evolve(state, evs[i]);
        i = i + 1;
    }
}

// The pure decision: state and command in, events out. No clock, no disk, no network.
fn decide_deposit(acct: borrow LedgerAccount, amt: Int, epoch: Int, seq: Int): Result[CqrsErr, Vec[LedgerEvent]] {
    ledger_decide(acct, LedgerCmd::Deposit(amt, epoch, seq))
}

pub fn main() {
    var acct = ledger_account_init();
    match ledger_decide(acct, LedgerCmd::OpenAccount(10, 840)) {
        Ok(evs) => { apply_all(acct, evs); },
        Err(e) => { print("open refused", e); },
    }
    match decide_deposit(acct, 1000, 3, 1) {
        Ok(evs) => { apply_all(acct, evs); },
        Err(e) => { print("deposit refused", e); },
    }

    // An epoch older than the one the state already saw is refused.
    match decide_deposit(acct, 100, 2, 2) {
        Ok(_) => { print("stale epoch accepted"); },
        Err(e) => { print("stale epoch", e); },
    }

    match ledger_decide(acct, LedgerCmd::PlaceHold(7, 400, 840, 3, 3)) {
        Ok(evs) => { apply_all(acct, evs); },
        Err(e) => { print("hold refused", e); },
    }
    match ledger_decide(acct, LedgerCmd::CaptureHold(7, 150, 3, 4)) {
        Ok(evs) => { apply_all(acct, evs); },
        Err(e) => { print("capture refused", e); },
    }
    match ledger_decide(acct, LedgerCmd::TransferOut(2, 100, 3, 5)) {
        Ok(evs) => { apply_all(acct, evs); },
        Err(e) => { print("transfer refused", e); },
    }

    // A capture larger than the held amount is refused before any event exists.
    match ledger_decide(acct, LedgerCmd::CaptureHold(7, 9999, 3, 6)) {
        Ok(_) => { print("over-capture accepted"); },
        Err(e) => { print("over-capture", e); },
    }

    print("state", acct.account_id, acct.ccy, acct.posted_minor, acct.held_minor, acct.active_epoch, acct.version, acct.opened);

    // The same decision written straight into a POD batch for the event store (no Vec allocated).
    var batch = bytes_with_cap(128);
    match ledger_decide_into(acct, LedgerCmd::ReleaseHold(7, 50, 3, 6), batch) {
        Ok(n) => {
            print("queued", n, cqrs_batch_count(batch));
            match cqrs_batch_read_at(batch, 0) {
                Ok(rec) => { print("record", rec.version, rec.event_type, rec.arg0, rec.arg1, rec.arg2, rec.arg3); },
                Err(e) => { print("record refused", e); },
            }
        },
        Err(e) => { print("queue refused", e); },
    }

    match stream_version_new(acct.version) {
        Ok(v) => { print("version", stream_version_get(v), stream_version_get(stream_version_next(v))); },
        Err(e) => { print("version refused", e); },
    }
}
```

Run with `$CAIMAN_PROTO` on both engines:

Output: `examples/recipes/036-pure-ddd-cqrs-decide-and-evolve.expected`
```
stale epoch CqrsErr::StaleEpoch
over-capture CqrsErr::InvalidCommand
state 10 840 750 250 3 5 true
queued 1 1
record 6 5 7 50 3 6
version 5 6
```

## Why it is safe

- `decide_deposit` and `ledger_decide` declare no effect: they read state and a command and return events, so a decision can be replayed.
- `ledger_evolve` is the writer this recipe uses and takes the state as `var`, so the version and the epoch move through events here; the fields of the state are public, so the type system does not stop another writer.
- A stale epoch and an over-large capture are `CqrsErr` values, matched before any event exists.
- `StreamVersion` is opaque outside `std/cqrs`: a version is read with `stream_version_get` and stepped with `stream_version_next`.

## Wrong attempt

Reading a limits file inside the pure decision gives that decision a `Disk` effect; the compiler refuses the first function that does not declare it.

Wrong source: `examples/recipes/036-pure-ddd-cqrs-decide-and-evolve.wrong.cm`
```
// Recipe 036: decide and evolve a ledger aggregate with `std.cqrs`. `ledger_decide` turns state and a command into
// events without touching the world, `ledger_evolve` folds them, and `ledger_decide_into` writes the same decision
// into a POD batch for the event store. A stale fencing epoch and an over-large capture are refused as values.
import std.cqrs.core;
import std.io;

fn apply_all(state: var LedgerAccount, evs: Vec[LedgerEvent]) {
    var i = 0;
    while i < vec_len(evs) {
        ledger_evolve(state, evs[i]);
        i = i + 1;
    }
}

// The pure decision: state and command in, events out. No clock, no disk, no network.
fn decide_deposit(acct: borrow LedgerAccount, amt: Int, epoch: Int, seq: Int): Result[CqrsErr, Vec[LedgerEvent]] {
    discard io_file_read_path("limits.txt", 4096);
    ledger_decide(acct, LedgerCmd::Deposit(amt, epoch, seq))
}

pub fn main() {
    var acct = ledger_account_init();
    match ledger_decide(acct, LedgerCmd::OpenAccount(10, 840)) {
        Ok(evs) => { apply_all(acct, evs); },
        Err(e) => { print("open refused", e); },
    }
    match decide_deposit(acct, 1000, 3, 1) {
        Ok(evs) => { apply_all(acct, evs); },
        Err(e) => { print("deposit refused", e); },
    }

    // An epoch older than the one the state already saw is refused.
    match decide_deposit(acct, 100, 2, 2) {
        Ok(_) => { print("stale epoch accepted"); },
        Err(e) => { print("stale epoch", e); },
    }

    match ledger_decide(acct, LedgerCmd::PlaceHold(7, 400, 840, 3, 3)) {
        Ok(evs) => { apply_all(acct, evs); },
        Err(e) => { print("hold refused", e); },
    }
    match ledger_decide(acct, LedgerCmd::CaptureHold(7, 150, 3, 4)) {
        Ok(evs) => { apply_all(acct, evs); },
        Err(e) => { print("capture refused", e); },
    }
    match ledger_decide(acct, LedgerCmd::TransferOut(2, 100, 3, 5)) {
        Ok(evs) => { apply_all(acct, evs); },
        Err(e) => { print("transfer refused", e); },
    }

    // A capture larger than the held amount is refused before any event exists.
    match ledger_decide(acct, LedgerCmd::CaptureHold(7, 9999, 3, 6)) {
        Ok(_) => { print("over-capture accepted"); },
        Err(e) => { print("over-capture", e); },
    }

    print("state", acct.account_id, acct.ccy, acct.posted_minor, acct.held_minor, acct.active_epoch, acct.version, acct.opened);

    // The same decision written straight into a POD batch for the event store (no Vec allocated).
    var batch = bytes_with_cap(128);
    match ledger_decide_into(acct, LedgerCmd::ReleaseHold(7, 50, 3, 6), batch) {
        Ok(n) => {
            print("queued", n, cqrs_batch_count(batch));
            match cqrs_batch_read_at(batch, 0) {
                Ok(rec) => { print("record", rec.version, rec.event_type, rec.arg0, rec.arg1, rec.arg2, rec.arg3); },
                Err(e) => { print("record refused", e); },
            }
        },
        Err(e) => { print("queue refused", e); },
    }

    match stream_version_new(acct.version) {
        Ok(v) => { print("version", stream_version_get(v), stream_version_get(stream_version_next(v))); },
        Err(e) => { print("version refused", e); },
    }
}
```

The compiler prints the same message on both engines:

Message: `examples/recipes/036-pure-ddd-cqrs-decide-and-evolve.wrong.expected_err`
```
error[E0301]: function `main` uses effect `Disk` it did not declare (via call to `decide_deposit`) at line 27
help: add `with Disk` to `main` or move the call out of it
```

## Fix

Keep the decision pure: read the limit outside and pass it in. Adding `with Disk` to `main` would compile, but the decision would then be allowed to touch the disk.

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -2,7 +2,6 @@
 // events without touching the world, `ledger_evolve` folds them, and `ledger_decide_into` writes the same decision
 // into a POD batch for the event store. A stale fencing epoch and an over-large capture are refused as values.
 import std.cqrs.core;
-import std.io;
 
 fn apply_all(state: var LedgerAccount, evs: Vec[LedgerEvent]) {
     var i = 0;
@@ -14,7 +13,6 @@
 
 // The pure decision: state and command in, events out. No clock, no disk, no network.
 fn decide_deposit(acct: borrow LedgerAccount, amt: Int, epoch: Int, seq: Int): Result[CqrsErr, Vec[LedgerEvent]] {
-    discard io_file_read_path("limits.txt", 4096);
     ledger_decide(acct, LedgerCmd::Deposit(amt, epoch, seq))
 }
 
```

## See also

- [Structs, enums and `match`](../spec/LANGUAGE_GUIDE.md) (guide section 4)
- [Result, `?` and errors](../spec/LANGUAGE_GUIDE.md) (guide section 6)
- [Effects](../spec/LANGUAGE_GUIDE.md) (guide section 9)
- [Common compile errors](../spec/LANGUAGE_GUIDE.md) (guide section 17)
