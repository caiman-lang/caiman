# Close a linear resource automatically on every ? exit with with

Status: current
Area: recipes
Covers: examples/recipes, tools/check_recipes.py

Tags: resource, with, try, result, ownership
Goal: bind a `resource type` with `with` so `.close()` runs automatically on both normal return and `?` early errors
Guide: 6, 7
Wrong: examples/recipes/018-with-linear-resource-and-try.wrong.cm

## Program

Define `resource type Handle closes AppErr` with an `on_unwind` handler, then open it inside `with h = open_h(fd)? { ... }`. When `step(h, ok)?` returns `Err(AppErr::Failed)`, the `with` block closes `h` automatically before propagating the error.

Source: `examples/recipes/018-with-linear-resource-and-try.cm`
```
// Recipe 018: bind a `resource type` with `with h = open_h(fd)? { ... }` so the compiler guarantees `h.close()` runs
// on both normal exit and `?` early error exits.
enum AppErr { Closed, Failed }
impl Error for AppErr { code: "E_APP", retryable: false, personal: false }

resource type Handle closes AppErr {
    fd: Int,
    on_unwind(self) { discard self.close(); }
}

fn open_h(fd: Int): Result[AppErr, Handle] {
    if fd < 0 { Err(AppErr::Failed) } else { Ok(Handle { fd: fd }) }
}

fn step(h: borrow Handle, ok: Bool): Result[AppErr, Int] {
    if ok { Ok(h.fd * 10) } else { Err(AppErr::Failed) }
}

fn run_step(fd: Int, ok: Bool): Result[AppErr, Int] {
    with h = open_h(fd)? {
        let v = step(h, ok)?;
        Ok(v)
    }
}

pub fn main() {
    print("ok", run_step(3, true));
    print("step err", run_step(3, false));
    print("open err", run_step(-1, true));
}
```

Run with `$CAIMAN_PROTO` on both engines:

Output: `examples/recipes/018-with-linear-resource-and-try.expected`
```
ok Ok(30)
step err Err(AppErr::Failed)
open err Err(AppErr::Failed)
```

## Why it is safe

- `Handle` is a linear `resource type`, so the compiler requires it to be closed on every exit path.
- `with h = open_h(fd)?` inserts `.close()` on both the normal exit and the `?` early-error exit at `step(h, ok)?`.
- `step` takes `h: borrow Handle`, so it reads `h.fd` without moving or closing the resource early.

## Wrong attempt

Using `let h = open_h(fd)?;` and calling `step(h, ok)?` leaves `h` unclosed on the `?` error branch:

Wrong source: `examples/recipes/018-with-linear-resource-and-try.wrong.cm`
```
// Recipe 018: bind a `resource type` with `with h = open_h(fd)? { ... }` so the compiler guarantees `h.close()` runs
// on both normal exit and `?` early error exits.
enum AppErr { Closed, Failed }
impl Error for AppErr { code: "E_APP", retryable: false, personal: false }

resource type Handle closes AppErr {
    fd: Int,
    on_unwind(self) { discard self.close(); }
}

fn open_h(fd: Int): Result[AppErr, Handle] {
    if fd < 0 { Err(AppErr::Failed) } else { Ok(Handle { fd: fd }) }
}

fn step(h: borrow Handle, ok: Bool): Result[AppErr, Int] {
    if ok { Ok(h.fd * 10) } else { Err(AppErr::Failed) }
}

fn run_step(fd: Int, ok: Bool): Result[AppErr, Int] {
    let h = open_h(fd)?;
    let v = step(h, ok)?;
    discard h.close();
    Ok(v)
}

pub fn main() {
    print("ok", run_step(3, true));
    print("step err", run_step(3, false));
    print("open err", run_step(-1, true));
}
```

The compiler prints the same message on both engines:

Message: `examples/recipes/018-with-linear-resource-and-try.wrong.expected_err`
```
error[E0107]: resource `h` (declared at line 20) is not closed before this exit at line 21
help: call `h.close()` before this exit, or move it; or bind it in a `with` scope (`with r = ... { ... }`)
```

## Fix

Replace the manual `let` + `discard h.close()` with a `with h = open_h(fd)?` block:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -17,10 +17,10 @@
 }
 
 fn run_step(fd: Int, ok: Bool): Result[AppErr, Int] {
-    let h = open_h(fd)?;
-    let v = step(h, ok)?;
-    discard h.close();
-    Ok(v)
+    with h = open_h(fd)? {
+        let v = step(h, ok)?;
+        Ok(v)
+    }
 }
 
 pub fn main() {
```

## See also

- [Result, `?` and errors](../spec/LANGUAGE_GUIDE.md) (guide section 6)
- [Ownership: move, borrow, var, unique, freeing](../spec/LANGUAGE_GUIDE.md) (guide section 7)
