# Build a structured error and its RFC 9457 problem card with std.err

Status: current
Area: recipes
Covers: examples/recipes, std/err/err.cm, std/err/problem.cm, std/err/firewall.cm, tools/check_recipes.py

Tags: errors, result, problem, json, opaque
Goal: turn a domain error into a 48-byte `AppError` with causal breadcrumbs and hand back one RFC 9457 problem document that leaks nothing
Guide: 4, 6, 17
Wrong: examples/recipes/030-structured-apperror-and-rfc9457-problem.wrong.cm

## Program

Declare a domain error, lift it into an `AppError` with `err_new`, add a context breadcrumb and a typed code frame to the request's `CauseBuf`, opt the error into `ProblemKind::Conflict` with a safe public message, and translate it once with `err_to_problem_firewall`. The second request reuses the buffer with `cause_buf_reset` and shows that an error that never opted into a public kind fails closed to 500.

Source: `examples/recipes/030-structured-apperror-and-rfc9457-problem.cm`
```
// Recipe 030: build a 48-byte `AppError` with lazy causal breadcrumbs in a `CauseBuf`, opt it into a public
// `ProblemKind`, and translate it once through the fail-closed RFC 9457 firewall. An error that never opted in
// becomes a 500 with the canonical internal detail, whatever its breadcrumbs say.
import std.err.err;
import std.err.problem;
import std.err.firewall;

enum HoldErr { SeatTaken }
impl Error for HoldErr { code: "E_HOLD", retryable: false, personal: false }

// Pure decision: no clock, no disk, no network. The error carries a context breadcrumb and a typed code frame.
fn hold_seat(buf: var CauseBuf, seat: Int): Result[AppError, Int] {
    if seat <= 0 {
        let root = HoldErr::SeatTaken;
        let e0 = err_new(root, seat);
        let e1 = err_context(buf, e0, "checkout.hold", 42);
        let e2 = err_with_kv_code(buf, e1, "sqlstate", "40001");
        return Err(err_public(buf, e2, ProblemKind::Conflict, "SEAT_TAKEN", "seat is already held"));
    }
    Ok(seat)
}

pub fn main() {
    var buf = cause_buf_new();
    print("lazy bytes", cause_buf_allocated_bytes(buf));
    match hold_seat(buf, 0) {
        Ok(seat) => print("held", seat),
        Err(e) => {
            print("root", err_root_code(e), "frames", err_frame_count(e), "bytes", cause_buf_allocated_bytes(buf));
            let p = err_to_problem_firewall(buf, e, "00112233445566778899aabbccddeeff", "/v1/seats/12");
            print("problem", problem_status(p), problem_code(p), problem_title(p), problem_type_uri(p));
            var wire = bytes_with_cap(512);
            discard problem_encode_json(wire, p);
            match str_from_bytes(wire) { Ok(s) => print(s), Err(_) => print("bad json") }
        },
    }
    // Second request on the same buffer: an error that never opted into a public kind fails closed to 500.
    cause_buf_reset(buf);
    let root2 = HoldErr::SeatTaken;
    let hidden = err_context(buf, err_new(root2, 7), "checkout.hold", 43);
    let p2 = err_to_problem_firewall(buf, hidden, "00112233445566778899aabbccddeeff", "/v1/seats/13");
    print("unopted", problem_status(p2), problem_code(p2), problem_detail(p2));
}
```

Run with `$CAIMAN_PROTO` on both engines:

Output: `examples/recipes/030-structured-apperror-and-rfc9457-problem.expected`
```
lazy bytes 0
root E_HOLD frames 2 bytes 512
problem 409 SEAT_TAKEN Conflict urn:caiman:problem:conflict
{"type":"urn:caiman:problem:conflict","title":"Conflict","status":409,"detail":"seat is already held","instance":"/v1/seats/12","code":"SEAT_TAKEN","trace_id":"00112233445566778899aabbccddeeff","retryable":false}
unopted 500 INTERNAL_ERROR An internal error occurred.
```

## Why it is safe

- `AppError`, `CauseBuf` and `Problem` are opaque outside `std/err`, so only `err_new`/`err_lift`, the `err_*` recorders and the firewall can build or open them.
- `hold_seat` declares no effect: the decision reads no clock, disk or socket, so the same seat number gives the same error.
- The `CauseBuf` allocates nothing until the first breadcrumb (0 bytes, then 512), and `cause_buf_reset` clears it for the next request.
- `err_to_problem_firewall` is the only way to a `Problem`: an error without a public kind becomes a 500 with the canonical detail.

## Wrong attempt

Putting a `Classified[Str]` into the public message of `err_public` is rejected: the public slot takes a plain `Str`, so a tainted value cannot reach the wire by accident.

Wrong source: `examples/recipes/030-structured-apperror-and-rfc9457-problem.wrong.cm`
```
// Recipe 030: build a 48-byte `AppError` with lazy causal breadcrumbs in a `CauseBuf`, opt it into a public
// `ProblemKind`, and translate it once through the fail-closed RFC 9457 firewall. An error that never opted in
// becomes a 500 with the canonical internal detail, whatever its breadcrumbs say.
import std.err.err;
import std.err.problem;
import std.err.firewall;

enum HoldErr { SeatTaken }
impl Error for HoldErr { code: "E_HOLD", retryable: false, personal: false }

// Pure decision: no clock, no disk, no network. The error carries a context breadcrumb and a typed code frame.
fn hold_seat(buf: var CauseBuf, seat: Int): Result[AppError, Int] {
    if seat <= 0 {
        let root = HoldErr::SeatTaken;
        let e0 = err_new(root, seat);
        let e1 = err_context(buf, e0, "checkout.hold", 42);
        let e2 = err_with_kv_code(buf, e1, "sqlstate", "40001");
        return Err(err_public(buf, e2, ProblemKind::Conflict, "SEAT_TAKEN", classify("seat 12 held for card ****1111")));
    }
    Ok(seat)
}

pub fn main() {
    var buf = cause_buf_new();
    print("lazy bytes", cause_buf_allocated_bytes(buf));
    match hold_seat(buf, 0) {
        Ok(seat) => print("held", seat),
        Err(e) => {
            print("root", err_root_code(e), "frames", err_frame_count(e), "bytes", cause_buf_allocated_bytes(buf));
            let p = err_to_problem_firewall(buf, e, "00112233445566778899aabbccddeeff", "/v1/seats/12");
            print("problem", problem_status(p), problem_code(p), problem_title(p), problem_type_uri(p));
            var wire = bytes_with_cap(512);
            discard problem_encode_json(wire, p);
            match str_from_bytes(wire) { Ok(s) => print(s), Err(_) => print("bad json") }
        },
    }
    // Second request on the same buffer: an error that never opted into a public kind fails closed to 500.
    cause_buf_reset(buf);
    let root2 = HoldErr::SeatTaken;
    let hidden = err_context(buf, err_new(root2, 7), "checkout.hold", 43);
    let p2 = err_to_problem_firewall(buf, hidden, "00112233445566778899aabbccddeeff", "/v1/seats/13");
    print("unopted", problem_status(p2), problem_code(p2), problem_detail(p2));
}
```

The compiler prints the same message on both engines:

Message: `examples/recipes/030-structured-apperror-and-rfc9457-problem.wrong.expected_err`
```
warning[W1505]: package `std` has 404 top-level items (limit 400)
error[E1401]: type mismatch: expected String, found Classified[String] at line 18
help: give a value of type String here, or change what it is used for
```

## Fix

Pass a plain safe message; a classified value never enters the public problem.

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -15,7 +15,7 @@
         let e0 = err_new(root, seat);
         let e1 = err_context(buf, e0, "checkout.hold", 42);
         let e2 = err_with_kv_code(buf, e1, "sqlstate", "40001");
-        return Err(err_public(buf, e2, ProblemKind::Conflict, "SEAT_TAKEN", classify("seat 12 held for card ****1111")));
+        return Err(err_public(buf, e2, ProblemKind::Conflict, "SEAT_TAKEN", "seat is already held"));
     }
     Ok(seat)
 }
```

## See also

- [Structs, enums and `match`](../spec/LANGUAGE_GUIDE.md) (guide section 4)
- [Result, `?` and errors](../spec/LANGUAGE_GUIDE.md) (guide section 6)
- [Common compile errors](../spec/LANGUAGE_GUIDE.md) (guide section 17)
