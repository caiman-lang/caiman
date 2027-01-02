# Export a freestanding C11 library from a package

Status: current
Area: recipes
Covers: examples/recipes, prototype/src/lib.rs, tools/check_recipes.py
Tags: export, c11, library, packages, abi
Goal: turn a package's `@export` functions into C11 entry points and check them on both engines
Guide: 2, 15, 17
Run: examples/recipes/044-freestanding-c11-static-library-export/app/main.cm
Wrong: examples/recipes/044-freestanding-c11-static-library-export/app/main.wrong.cm

## Program

Package `lib` holds two `@export` functions, and each one becomes a C11 entry point under the symbol it names. `caiman-proto --emit-c-lib <out_dir> examples/recipes/044-freestanding-c11-static-library-export/lib/lib.cm` writes `<out_dir>/lib.c` and `<out_dir>/lib.h` without invoking `cc`; the header declares `int64_t cm_score_add(int64_t a, int64_t b)` and `int64_t cm_score_scale(int64_t v, int64_t k)` beside `cm_runtime_init` and `cm_runtime_shutdown`. The tool emits source and header only: a static archive is two more shell steps, `cc -std=c11 -O2 -ffp-contract=off -fvisibility=hidden -c lib.c -o lib.o` and `ar rcs liblib.a lib.o`.

A recipe program cannot run a shell command, so `app/main.cm` calls the same entry points from Caiman, and both engines print the same four lines. The emit step below was run for real in a clean directory holding a copy of `lib` and this `main.c`:

    #include <stdio.h>
    #include "lib.h"

    int main(void) {
        cm_runtime_init();
        printf("add %lld scale %lld\n", (long long)cm_score_add(2, 40), (long long)cm_score_scale(3, 7));
        cm_runtime_shutdown();
        return 0;
    }

    $ caiman-proto --emit-c-lib out lib/lib.cm
    $ ls out
    lib.c
    lib.h
    $ cc -std=c11 -O2 -ffp-contract=off -fvisibility=hidden -c out/lib.c -o out/lib.o
    $ ar rcs out/liblib.a out/lib.o
    $ cc -std=c11 -O2 -Iout main.c out/liblib.a -o main
    $ ./main
    add 42 scale 21

Every command exited 0, and the four that print nothing are the emit, the compile, the archive and the link. The linked C caller prints the same two numbers as the Caiman program, so the archive really exports `cm_score_add` and `cm_score_scale`.

Source: `examples/recipes/044-freestanding-c11-static-library-export/app/main.cm`
```
// Recipe 044: a freestanding C11 library export. Package `lib` holds the `@export` entry points; this program calls
// them and compares the answers, so the recipe verifies itself on both engines. The emit step is a shell command.
import lib.lib;

pub fn wrap(n: Int): Int {
    score_add(n, 1)
}

pub fn main() {
    print("add", score_add(2, 40));
    print("scale", score_scale(3, 7));
    print("wrap", wrap(41));
    print("same", score_add(2, 40) == 42 && score_scale(3, 7) == 21 && wrap(41) == 42);
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/044-freestanding-c11-static-library-export/app/main.expected`
```
add 42
scale 21
wrap 42
same true
```

## Why it is safe

- The exported signatures use `Int` only, so the emitted header has plain `int64_t` parameters and no Caiman type crosses the C boundary.
- `app` lists `lib` in `depends` and sits one layer above it, and its exposed `wrap` names only `Int`, so nothing of `lib` crosses the package boundary either.
- `main` declares no effect, so the emitted C needs no runtime service beyond `cm_runtime_init`.
- The last printed line compares the Caiman answers with the expected numbers; the C entry points themselves are checked by the shell transcript above, not by this program.

## Wrong attempt

An exposed item may name only the types its own package exposes, or a package listed in `shared`. Here `wrap` is exposed by `app` and answers `lib`'s `Score`:

Wrong source: `examples/recipes/044-freestanding-c11-static-library-export/app/main.wrong.cm`
```
// Recipe 044: a freestanding C11 library export. Package `lib` holds the `@export` entry points; this program calls
// them and compares the answers, so the recipe verifies itself on both engines. The emit step is a shell command.
import lib.lib;

pub fn wrap(n: Int): Score {
    Score { v: score_add(n, 1) }
}

pub fn main() {
    print("add", score_add(2, 40));
    print("scale", score_scale(3, 7));
    print("wrap", wrap(41));
    print("same", score_add(2, 40) == 42 && score_scale(3, 7) == 21 && wrap(41) == 42);
}
```

The compiler stops with the same message on both engines:

Message: `examples/recipes/044-freestanding-c11-static-library-export/app/main.wrong.expected_err`
```
error[E1505]: exposed item `wrap` of package `app` has the type `Score` of package `lib` in its signature; translate at the boundary or list `lib` in `shared` at line 5 of <root>/examples/recipes/044-freestanding-c11-static-library-export/app/main.wrong.cm
```

## Fix

Keep the boundary plain and answer an `Int`:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -2,8 +2,8 @@
 // them and compares the answers, so the recipe verifies itself on both engines. The emit step is a shell command.
 import lib.lib;
 
-pub fn wrap(n: Int): Score {
-    Score { v: score_add(n, 1) }
+pub fn wrap(n: Int): Int {
+    score_add(n, 1)
 }
 
 pub fn main() {
```

## See also

- [Types, numbers and widths](../spec/LANGUAGE_GUIDE.md) (guide section 2)
- [Packages (caiman.toml)](../spec/LANGUAGE_GUIDE.md) (guide section 15)
- [Common compile errors](../spec/LANGUAGE_GUIDE.md) (guide section 17)
