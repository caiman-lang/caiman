# Keep a card number in a Classified wrapper and reveal it only through an audit channel

Status: current
Area: recipes
Covers: examples/recipes, std/classified.cm, tools/check_recipes.py

Tags: classified, pii, security, channels, audit
Goal: show a stored card number masked, compare it without revealing it, and release it once only after its audit entry is accepted
Guide: 2, 7, 11, 17
Wrong: examples/recipes/031-classified-pii-firewall-and-audited-reveal.wrong.cm

## Program

Wrap the number with `classify`, print `cls_mask_last` and `cls_mask_full`, compare it with `cls_same_str`, then reveal it with `cls_reveal_str` on a one-slot `Fail` audit channel: the first reveal is accepted and recorded, the second finds the channel full and is refused.

Source: `examples/recipes/031-classified-pii-firewall-and-audited-reveal.cm`
```
// Recipe 031: keep a card number in a `Classified[Str]` taint wrapper, show only its masked tail, compare it without
// revealing it, and reveal it once through the audited `cls_reveal_str` channel. A full audit channel refuses the
// reveal, so a value never leaves its wrapper without an accepted audit entry.
import std.classified;

fn describe(pan: borrow Classified[Str]): Str {
    "masked " + cls_mask_last(pan, 4) + " full " + cls_mask_full(pan)
}

pub fn main() with Suspend {
    let pan: Classified[Str] = classify("4111111111111111");
    print(describe(pan), "same", cls_same_str(pan, classify("4111111111111111")), "other", cls_same_str(pan, classify("5500005555555559")));

    // One audit slot: the first reveal is accepted and recorded, the second finds the channel full and is refused.
    let audit: Channel[RevealEntry] = channel(1, Fail);
    match cls_reveal_str(pan, audit, 7, 1, 42, 3) {
        Ok(plain) => print("revealed", plain),
        Err(_) => print("refused"),
    }
    match cls_reveal_str(pan, audit, 7, 1, 43, 3) {
        Ok(_) => print("leaked"),
        Err(AuditFail::Refused) => print("second reveal refused"),
    }
    let entry = recv(audit);
    print("audit", entry.principal, entry.kind, entry.object, entry.reason);
}
```

Run with `$CAIMAN_PROTO` on both engines:

Output: `examples/recipes/031-classified-pii-firewall-and-audited-reveal.expected`
```
masked ****1111 full **** same true other false
revealed 4111111111111111
second reveal refused
audit 7 1 42 3
```

## Why it is safe

- `Classified[Str]` has no route to its inner value: `print`, `log` and `==` on it are compile errors, so display goes through `cls_mask_*` and comparison through `cls_same_str`.
- `cls_reveal_str` queues the `RevealEntry` first and releases the value only when the entry was accepted, so the second reveal on a full channel answers `Err(AuditFail::Refused)` with nothing released.
- `main` declares `with Suspend` because the reveal sends on a channel; the audit entry carries four `Int` codes and never the value.

## Wrong attempt

Printing the wrapper to see what is inside is rejected: a `Classified` value cannot reach `print`.

Wrong source: `examples/recipes/031-classified-pii-firewall-and-audited-reveal.wrong.cm`
```
// Recipe 031: keep a card number in a `Classified[Str]` taint wrapper, show only its masked tail, compare it without
// revealing it, and reveal it once through the audited `cls_reveal_str` channel. A full audit channel refuses the
// reveal, so a value never leaves its wrapper without an accepted audit entry.
import std.classified;

fn describe(pan: borrow Classified[Str]): Str {
    "masked " + cls_mask_last(pan, 4) + " full " + cls_mask_full(pan)
}

pub fn main() with Suspend {
    let pan: Classified[Str] = classify("4111111111111111");
    print(pan);

    // One audit slot: the first reveal is accepted and recorded, the second finds the channel full and is refused.
    let audit: Channel[RevealEntry] = channel(1, Fail);
    match cls_reveal_str(pan, audit, 7, 1, 42, 3) {
        Ok(plain) => print("revealed", plain),
        Err(_) => print("refused"),
    }
    match cls_reveal_str(pan, audit, 7, 1, 43, 3) {
        Ok(_) => print("leaked"),
        Err(AuditFail::Refused) => print("second reveal refused"),
    }
    let entry = recv(audit);
    print("audit", entry.principal, entry.kind, entry.object, entry.reason);
}
```

The compiler prints the same message on both engines:

Message: `examples/recipes/031-classified-pii-firewall-and-audited-reveal.wrong.expected_err`
```
error[E0406]: `Classified[String]` holds a Classified wrapper, so it cannot reach `print` at line 12
help: show it masked with `cls_mask_full` or `cls_mask_last` from std/classified.cm
```

## Fix

Show the masked tail with `cls_mask_last` instead, or reveal the value through the audit channel.

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -9,7 +9,7 @@
 
 pub fn main() with Suspend {
     let pan: Classified[Str] = classify("4111111111111111");
-    print(pan);
+    print(describe(pan), "same", cls_same_str(pan, classify("4111111111111111")), "other", cls_same_str(pan, classify("5500005555555559")));
 
     // One audit slot: the first reveal is accepted and recorded, the second finds the channel full and is refused.
     let audit: Channel[RevealEntry] = channel(1, Fail);
```

## See also

- [Types, numbers and widths](../spec/LANGUAGE_GUIDE.md) (guide section 2)
- [Ownership: move, borrow, var, unique, freeing](../spec/LANGUAGE_GUIDE.md) (guide section 7)
- [Channels, producer/consumer, cancellation](../spec/LANGUAGE_GUIDE.md) (guide section 11)
- [Common compile errors](../spec/LANGUAGE_GUIDE.md) (guide section 17)
