# Snapshot an aggregate, replay its tail and upcast old events with std.cqrs

Status: current
Area: recipes
Covers: examples/recipes, std/cqrs/core.cm, std/cqrs/projector.cm, std/cqrs/snapshot.cm, tools/check_recipes.py

Tags: cqrs, snapshot, crc, upcast, registry
Goal: take a CMSNAP01 snapshot with a CRC-32C over the state, load it with its digests, replay the tail after the resume version, and upcast v1 events to v2
Guide: 4, 6, 8, 17
Wrong: examples/recipes/037-cqrs-cmsnap01-snapshots-and-schema-upcasting.wrong.cm

## Program

Fold three decisions into an account, encode its 48-byte state block, seal it into a CMSNAP01 frame with `cqrs_snap_encode`, load it with `cqrs_snap_load_into` and show that another configuration digest is a `ConfigMismatch`. Then replay a tail of three records (one at the resume version, two v1 records) with `cqrs_replay_tail`, upcast one record with `cqrs_upcast_to`, call the upcaster registry by key, and flip a state byte to see the CRC check refuse the frame.

Source: `examples/recipes/037-cqrs-cmsnap01-snapshots-and-schema-upcasting.cm`
```
// Recipe 037: take a CMSNAP01 snapshot of an aggregate (CRC-32C over the state block), load it back with its
// configuration digests, replay the tail after the resume version with v1 records upcast to v2, and dispatch the
// upcaster registry one key at a time.
import std.cqrs.core;
import std.cqrs.projector;
import std.cqrs.snapshot;

fn apply_all(state: var LedgerAccount, evs: Vec[LedgerEvent]) {
    var i = 0;
    while i < vec_len(evs) {
        ledger_evolve(state, evs[i]);
        i = i + 1;
    }
}

pub fn main() {
    // 1. An account folded from three decisions, encoded as the 48-byte state block.
    var acct = ledger_account_init();
    match ledger_decide(acct, LedgerCmd::OpenAccount(50000, 840)) {
        Ok(evs) => { apply_all(acct, evs); },
        Err(e) => { print("open refused", e); },
    }
    match ledger_decide(acct, LedgerCmd::Deposit(100000, 4, 1)) {
        Ok(evs) => { apply_all(acct, evs); },
        Err(e) => { print("deposit refused", e); },
    }
    match ledger_decide(acct, LedgerCmd::PlaceHold(9, 25000, 840, 4, 2)) {
        Ok(evs) => { apply_all(acct, evs); },
        Err(e) => { print("hold refused", e); },
    }
    var state_bytes = bytes_with_cap(48);
    cqrs_account_encode_state(acct, state_bytes);
    print("state bytes", bytes_len(state_bytes));

    // 2. The snapshot frame: magic, CRC-32C of the state block, digests and resume offset.
    let cfg = 1885667171979194497;
    let rule = 1089357896855742840;
    var frame = bytes_with_cap(160);
    cqrs_snap_encode(frame, state_bytes, 0, 3, 42, cfg, rule);
    print("frame", bytes_len(frame), "format", bytes_get_be(frame, 16, 8));
    match str_from_bytes(slice(frame, 8, 8)) { Ok(s) => { print("magic", s); }, Err(_) => { print("magic unreadable"); } }
    print("state crc32c", bytes_get_be(frame, 48, 8));

    // 3. Load: the right digests pass, another configuration is a ConfigMismatch.
    var dst = bytes_with_cap(64);
    var restored = ledger_account_init();
    match cqrs_snap_load_into(frame, cfg, rule, dst) {
        Ok(meta) => { print("loaded", meta.gen, meta.partition, meta.resume, meta.state_len); },
        Err(e) => { print("load refused", e); },
    }
    match cqrs_snap_load_into(frame, cfg + 1, rule, dst) {
        Ok(_) => { print("wrong digest accepted"); },
        Err(e) => { print("wrong digest", e); },
    }
    match cqrs_account_decode_state(dst, 0) {
        Ok(s) => {
            restored = s;
            print("restored", s.account_id, s.ccy, s.posted_minor, s.held_minor, s.active_epoch, s.version, s.opened);
        },
        Err(e) => { print("state refused", e); },
    }

    // 4. Tail replay: records at or below the resume version are skipped, and v1 records are upcast to v2 first.
    var tail: Vec[PodEventRec] = [];
    vec_push(tail, PodEventRec { version: 42, event_type: 2, schema_ver: 2, fencing_epoch: 4, arg0: 1, arg1: 4, arg2: 20, arg3: 0 });
    vec_push(tail, PodEventRec { version: 43, event_type: 2, schema_ver: 1, fencing_epoch: 0, arg0: 5000, arg1: 5, arg2: 21, arg3: 0 });
    vec_push(tail, PodEventRec { version: 44, event_type: 5, schema_ver: 1, fencing_epoch: 0, arg0: 9, arg1: 5000, arg2: 5, arg3: 22 });
    match cqrs_replay_tail(restored, "acct/50000", tail, 42, 2) {
        Ok(n) => { print("replayed", n, restored.posted_minor, restored.held_minor, restored.active_epoch, restored.version); },
        Err(e) => { print("replay refused", e); },
    }

    // 5. The upcaster registry behind `cqrs_upcast_to`, keyed by event_type * 1000 + schema_ver.
    let v1 = pod_rec_to_envelope("acct/50000", tail[1]);
    match cqrs_upcast_to(v1, 2) {
        Ok(v2) => { print("upcast", v2.schema_ver, v2.fencing_epoch, v2.arg0, v2.arg1, v2.arg2, v2.arg3); },
        Err(e) => { print("upcast refused", e); },
    }
    match CQRS_STD_UPCASTERS.call(2001, v1) {
        Some(r) => { match r { Ok(e) => { print("registry", e.schema_ver, e.fencing_epoch); }, Err(e) => { print("registry refused", e); } } },
        None => { print("no registry entry"); },
    }
    match CQRS_STD_UPCASTERS.call(2002, v1) {
        Some(_) => { print("unexpected registry entry"); },
        None => { print("no upcaster for key 2002"); },
    }
    match cqrs_upcast_to(v1, 3) {
        Ok(_) => { print("v3 accepted"); },
        Err(e) => { print("v3", e); },
    }

    // 6. A flipped state byte: the CRC-32C check refuses the frame and the loader falls back to a cold start.
    bytes_put_be(frame, 88, 1, widen(bytes_get(frame, 88)) ^ 1);
    match cqrs_snap_load_into(frame, cfg, rule, dst) {
        Ok(_) => { print("corrupt frame accepted"); },
        Err(e) => { print("corrupt frame", e); },
    }
    print("cold start resume", cqrs_snap_load_or_cold(frame, cfg, rule, dst));
}
```

Run with `$CAIMAN_PROTO` on both engines:

Output: `examples/recipes/037-cqrs-cmsnap01-snapshots-and-schema-upcasting.expected`
```
state bytes 48
frame 136 format 1
magic CMSNAP01
state crc32c 2584761415
loaded 3 0 42 48
wrong digest CqrsErr::ConfigMismatch
restored 50000 840 100000 25000 4 3 true
replayed 2 105000 20000 5 5
upcast 2 5 5000 5 21 0
registry 2 5
no upcaster for key 2002
v3 UpcastErr::UnsupportedVersion
corrupt frame CqrsErr::CorruptSnapshot
cold start resume 0
```

## Why it is safe

- `cqrs_snap_encode` stores the CRC-32C of the state block in the frame and `cqrs_snap_load_into` recomputes it, so a flipped byte is `CorruptSnapshot` and `cqrs_snap_load_or_cold` falls back to a cold start.
- The frame is bound to a configuration: another `cfg_digest` or `rule_digest` is `ConfigMismatch`, not a silent load.
- `cqrs_replay_tail` skips records at or below the resume version, so a snapshot plus its tail folds to the same state as the full stream.
- `cqrs_upcast_to` walks the upcaster registry one schema version at a time and answers `UpcastErr::UnsupportedVersion` when a step is missing.

## Wrong attempt

Passing a `PodEventRec` from the batch straight to `cqrs_upcast_to` is rejected: the function takes an `EventEnvelope`.

Wrong source: `examples/recipes/037-cqrs-cmsnap01-snapshots-and-schema-upcasting.wrong.cm`
```
// Recipe 037: take a CMSNAP01 snapshot of an aggregate (CRC-32C over the state block), load it back with its
// configuration digests, replay the tail after the resume version with v1 records upcast to v2, and dispatch the
// upcaster registry one key at a time.
import std.cqrs.core;
import std.cqrs.projector;
import std.cqrs.snapshot;

fn apply_all(state: var LedgerAccount, evs: Vec[LedgerEvent]) {
    var i = 0;
    while i < vec_len(evs) {
        ledger_evolve(state, evs[i]);
        i = i + 1;
    }
}

pub fn main() {
    // 1. An account folded from three decisions, encoded as the 48-byte state block.
    var acct = ledger_account_init();
    match ledger_decide(acct, LedgerCmd::OpenAccount(50000, 840)) {
        Ok(evs) => { apply_all(acct, evs); },
        Err(e) => { print("open refused", e); },
    }
    match ledger_decide(acct, LedgerCmd::Deposit(100000, 4, 1)) {
        Ok(evs) => { apply_all(acct, evs); },
        Err(e) => { print("deposit refused", e); },
    }
    match ledger_decide(acct, LedgerCmd::PlaceHold(9, 25000, 840, 4, 2)) {
        Ok(evs) => { apply_all(acct, evs); },
        Err(e) => { print("hold refused", e); },
    }
    var state_bytes = bytes_with_cap(48);
    cqrs_account_encode_state(acct, state_bytes);
    print("state bytes", bytes_len(state_bytes));

    // 2. The snapshot frame: magic, CRC-32C of the state block, digests and resume offset.
    let cfg = 1885667171979194497;
    let rule = 1089357896855742840;
    var frame = bytes_with_cap(160);
    cqrs_snap_encode(frame, state_bytes, 0, 3, 42, cfg, rule);
    print("frame", bytes_len(frame), "format", bytes_get_be(frame, 16, 8));
    match str_from_bytes(slice(frame, 8, 8)) { Ok(s) => { print("magic", s); }, Err(_) => { print("magic unreadable"); } }
    print("state crc32c", bytes_get_be(frame, 48, 8));

    // 3. Load: the right digests pass, another configuration is a ConfigMismatch.
    var dst = bytes_with_cap(64);
    var restored = ledger_account_init();
    match cqrs_snap_load_into(frame, cfg, rule, dst) {
        Ok(meta) => { print("loaded", meta.gen, meta.partition, meta.resume, meta.state_len); },
        Err(e) => { print("load refused", e); },
    }
    match cqrs_snap_load_into(frame, cfg + 1, rule, dst) {
        Ok(_) => { print("wrong digest accepted"); },
        Err(e) => { print("wrong digest", e); },
    }
    match cqrs_account_decode_state(dst, 0) {
        Ok(s) => {
            restored = s;
            print("restored", s.account_id, s.ccy, s.posted_minor, s.held_minor, s.active_epoch, s.version, s.opened);
        },
        Err(e) => { print("state refused", e); },
    }

    // 4. Tail replay: records at or below the resume version are skipped, and v1 records are upcast to v2 first.
    var tail: Vec[PodEventRec] = [];
    vec_push(tail, PodEventRec { version: 42, event_type: 2, schema_ver: 2, fencing_epoch: 4, arg0: 1, arg1: 4, arg2: 20, arg3: 0 });
    vec_push(tail, PodEventRec { version: 43, event_type: 2, schema_ver: 1, fencing_epoch: 0, arg0: 5000, arg1: 5, arg2: 21, arg3: 0 });
    vec_push(tail, PodEventRec { version: 44, event_type: 5, schema_ver: 1, fencing_epoch: 0, arg0: 9, arg1: 5000, arg2: 5, arg3: 22 });
    match cqrs_replay_tail(restored, "acct/50000", tail, 42, 2) {
        Ok(n) => { print("replayed", n, restored.posted_minor, restored.held_minor, restored.active_epoch, restored.version); },
        Err(e) => { print("replay refused", e); },
    }

    // 5. The upcaster registry behind `cqrs_upcast_to`, keyed by event_type * 1000 + schema_ver.
    let v1 = pod_rec_to_envelope("acct/50000", tail[1]);
    match cqrs_upcast_to(tail[1], 2) {
        Ok(v2) => { print("upcast", v2.schema_ver, v2.fencing_epoch, v2.arg0, v2.arg1, v2.arg2, v2.arg3); },
        Err(e) => { print("upcast refused", e); },
    }
    match CQRS_STD_UPCASTERS.call(2001, v1) {
        Some(r) => { match r { Ok(e) => { print("registry", e.schema_ver, e.fencing_epoch); }, Err(e) => { print("registry refused", e); } } },
        None => { print("no registry entry"); },
    }
    match CQRS_STD_UPCASTERS.call(2002, v1) {
        Some(_) => { print("unexpected registry entry"); },
        None => { print("no upcaster for key 2002"); },
    }
    match cqrs_upcast_to(v1, 3) {
        Ok(_) => { print("v3 accepted"); },
        Err(e) => { print("v3", e); },
    }

    // 6. A flipped state byte: the CRC-32C check refuses the frame and the loader falls back to a cold start.
    bytes_put_be(frame, 88, 1, widen(bytes_get(frame, 88)) ^ 1);
    match cqrs_snap_load_into(frame, cfg, rule, dst) {
        Ok(_) => { print("corrupt frame accepted"); },
        Err(e) => { print("corrupt frame", e); },
    }
    print("cold start resume", cqrs_snap_load_or_cold(frame, cfg, rule, dst));
}
```

The compiler prints the same message on both engines:

Message: `examples/recipes/037-cqrs-cmsnap01-snapshots-and-schema-upcasting.wrong.expected_err`
```
warning[W1505]: package `std` has 429 top-level items (limit 400)
error[E1401]: type mismatch: expected EventEnvelope, found PodEventRec at line 75
help: give a value of type EventEnvelope here, or change what it is used for
```

## Fix

Wrap the record with `pod_rec_to_envelope` first.

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -72,7 +72,7 @@
 
     // 5. The upcaster registry behind `cqrs_upcast_to`, keyed by event_type * 1000 + schema_ver.
     let v1 = pod_rec_to_envelope("acct/50000", tail[1]);
-    match cqrs_upcast_to(tail[1], 2) {
+    match cqrs_upcast_to(v1, 2) {
         Ok(v2) => { print("upcast", v2.schema_ver, v2.fencing_epoch, v2.arg0, v2.arg1, v2.arg2, v2.arg3); },
         Err(e) => { print("upcast refused", e); },
     }
```

## See also

- [Structs, enums and `match`](../spec/LANGUAGE_GUIDE.md) (guide section 4)
- [Result, `?` and errors](../spec/LANGUAGE_GUIDE.md) (guide section 6)
- [Vectors, generics and maps (`Vec[T]`, `std/data.cm`)](../spec/LANGUAGE_GUIDE.md) (guide section 8)
- [Common compile errors](../spec/LANGUAGE_GUIDE.md) (guide section 17)
