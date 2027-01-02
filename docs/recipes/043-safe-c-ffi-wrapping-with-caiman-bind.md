# Wrap a C library behind a checked binding

Status: current
Area: recipes
Covers: examples/recipes, prototype/src/cbind.rs, tools/check_recipes.py
Tags: ffi, foreign, c, binding, effects
Goal: call a C library through a binding that names its effect, its reason and its destructor
Guide: 9, 15, 17
Run: examples/recipes/043-safe-c-ffi-wrapping-with-caiman-bind/app/main.cm
Wrong: examples/recipes/043-safe-c-ffi-wrapping-with-caiman-bind/app/main.wrong.cm

## Program

The package `app` declares one foreign library in `app/caiman.toml` (`[foreign.Demo]` with a header and the C source `demo_shim.c`), and `app/main.cm` holds what a binding looks like: a `resource type` whose `@foreign` names the destructor with `closes:`, one `@foreign` function per symbol with a `reason:`, and a wrapper that declares `with Foreign[Demo]`.

The manifest has to name a header `cc` can find, because the generated C includes it to check every prototype. This recipe's library is one C file inside the package, so the manifest names `stdint.h`, the header that file includes; a binding to a real library names that library's header, as `std/crypto` names `openssl/evp.h`.

The `caiman bind` step needs no compiled library and is not part of the program: `caiman bind inspect app/demo_api.h --lib Demo -o demo.cbind.toml` reads the header in the package and writes the contract (the stem, the library, the link names, and one `[[fn]]` entry per symbol with its C and Caiman types). `caiman bind generate` then writes the C shim and the `.cm` module. `app/main.cm` is that module's shape, written by hand so the recipe can quote it: the interpreter runs the stand-in body of `demo_add_raw`, and `--run-c` compiles `demo_shim.c` and calls the real `demo_add`.

The program declares `DemoHandle` and opens none. A `@foreign` function whose signature names a handle has no stand-in body: the interpreter stops at its first call with `foreign function ... has no stand-in body; run it with --run-c`, so a program that opened a handle could not run on both engines, and this recipe's program has to. `examples/ffi_handles` is the program that opens, uses and closes a handle under `--run-c`.

Source: `examples/recipes/043-safe-c-ffi-wrapping-with-caiman-bind/app/main.cm`
```
// Recipe 043: bind a C library safely. `caiman bind inspect` turns a header into a contract, and the declarations
// below are the shape a generated module has: one effect per library, a stated reason for every symbol, and a
// `closes:` destructor for the handle. The interpreter runs the stand-in body; the C engine calls the symbol.
enum DemoErr { Closed }
impl Error for DemoErr { code: "E_DEMO", retryable: false, personal: false }

// The handle the library hands out: the program never looks inside it and closes it exactly once.
@foreign(lib: Demo, reason: "frees the handle the library handed out and keeps nothing", closes: demo_close)
resource type DemoHandle closes DemoErr { }

// One declaration per symbol, with the `Int64` types the contract reports. The body is the interpreter's stand-in;
// the C engine calls `demo_add` in demo_shim.c.
@foreign(lib: Demo, reason: "adds two 64-bit integers and keeps nothing", symbol: "demo_add")
fn demo_add_raw(a: Int64, b: Int64): Int64 with Foreign[Demo] {
    a + b
}

// The wrapper the program calls: it names the library effect it performs.
fn demo_add(a: Int64, b: Int64): Int64 with Foreign[Demo] {
    demo_add_raw(a, b)
}

pub fn main() with Foreign[Demo] {
    print("add", demo_add(2, 40));
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/043-safe-c-ffi-wrapping-with-caiman-bind/app/main.expected`
```
add 42
```

## Why it is safe

- `DemoHandle` is a `resource type` with a `closes:` destructor and no fields; this program declares the type and opens no handle, because a handle has no interpreter stand-in.
- Every `@foreign` declaration names its library and a reason, and only a package whose manifest declares that library may write one, so a foreign call cannot appear where it was not asked for.
- The wrapper declares `with Foreign[Demo]`, so the effect shows in the signature of every caller, `main` included.
- The stand-in body is the interpreter's only: the C engine links `demo_shim.c` and calls `demo_add`, and both engines print the same number.

## Wrong attempt

The call performs the library effect, so `main` has to declare it:

Wrong source: `examples/recipes/043-safe-c-ffi-wrapping-with-caiman-bind/app/main.wrong.cm`
```
// Recipe 043: bind a C library safely. `caiman bind inspect` turns a header into a contract, and the declarations
// below are the shape a generated module has: one effect per library, a stated reason for every symbol, and a
// `closes:` destructor for the handle. The interpreter runs the stand-in body; the C engine calls the symbol.
enum DemoErr { Closed }
impl Error for DemoErr { code: "E_DEMO", retryable: false, personal: false }

// The handle the library hands out: the program never looks inside it and closes it exactly once.
@foreign(lib: Demo, reason: "frees the handle the library handed out and keeps nothing", closes: demo_close)
resource type DemoHandle closes DemoErr { }

// One declaration per symbol, with the `Int64` types the contract reports. The body is the interpreter's stand-in;
// the C engine calls `demo_add` in demo_shim.c.
@foreign(lib: Demo, reason: "adds two 64-bit integers and keeps nothing", symbol: "demo_add")
fn demo_add_raw(a: Int64, b: Int64): Int64 with Foreign[Demo] {
    a + b
}

// The wrapper the program calls: it names the library effect it performs.
fn demo_add(a: Int64, b: Int64): Int64 with Foreign[Demo] {
    demo_add_raw(a, b)
}

pub fn main() {
    print("add", demo_add(2, 40));
}
```

The compiler stops with the same message on both engines:

Message: `examples/recipes/043-safe-c-ffi-wrapping-with-caiman-bind/app/main.wrong.expected_err`
```
error[E0301]: function `main` uses effect `Foreign[Demo]` it did not declare (via call to `demo_add`) at line 24
help: add `with Foreign[Demo]` to `main` or move the call out of it
```

## Fix

Declare the library effect on `main`:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -20,6 +20,6 @@
     demo_add_raw(a, b)
 }
 
-pub fn main() {
+pub fn main() with Foreign[Demo] {
     print("add", demo_add(2, 40));
 }
```

## See also

- [Effects](../spec/LANGUAGE_GUIDE.md) (guide section 9)
- [Packages (caiman.toml)](../spec/LANGUAGE_GUIDE.md) (guide section 15)
- [Foreign functions (`@foreign`)](../spec/LANGUAGE_GUIDE.md) (guide section 15b)
- [Common compile errors](../spec/LANGUAGE_GUIDE.md) (guide section 17)
