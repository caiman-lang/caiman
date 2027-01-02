# Split a program into two packages and import one

Status: current
Area: recipes
Covers: examples/recipes, tools/check_recipes.py

Tags: packages, import, manifest, exposes
Goal: put a function in a library package, list it in the manifest and call it from another package
Guide: 15
Run: examples/recipes/012-package-manifest-and-import/app/main.cm
Wrong: examples/recipes/012-package-manifest-and-import/app/main.wrong.cm

## Program

A package is a directory with a `caiman.toml`. `lib/caiman.toml` names the package (`package = "lib"`, layer 2, `depends = []`) and lists the one item it offers (`exposes = ["double"]`); `lib/lib.cm` defines `double` and `secret`. `app/caiman.toml` is layer 3 and `depends = ["lib"]`; `app/main.cm` writes `import lib.lib;`, a line before the first item, which loads `lib/lib.cm`: the file is looked up in the directory of `main.cm`, then in each parent directory, and is found in the parent of `app/`. Beside the entry in `app/` sit its manifest and the recipe's `main.expected`, `main.wrong.cm` and `main.wrong.expected_err`, seven files in all.

Source: `examples/recipes/012-package-manifest-and-import/app/main.cm`
```
// Recipe 012: two packages. `app` imports `lib` and calls the one function that `lib` exposes.
import lib.lib;

pub fn main() {
    print("double", double(21));
}
```

Run on the interpreter and with `--run-c`, it prints:

Output: `examples/recipes/012-package-manifest-and-import/app/main.expected`
```
double 42
```

## Why it is safe

- A package exposes only what its `caiman.toml` lists: `lib` lists `double`, so `secret` stays private to `lib` even though it is written `pub`.
- `app` may use `lib` because it lists `lib` in `depends` and sits in a higher layer (3 above 2), so the dependencies cannot form a cycle.
- Nothing here has an effect: `double` is a pure function of its argument, and `main` only prints.

## Wrong attempt

Calling `secret`, which `lib` defines but does not list in `exposes`, is the usual slip when a function seems to be there:

Wrong source: `examples/recipes/012-package-manifest-and-import/app/main.wrong.cm`
```
// Recipe 012: two packages. `app` imports `lib` and calls the one function that `lib` exposes.
import lib.lib;

pub fn main() {
    print("double", secret(21));
}
```

The compiler stops with the same message on both engines, and names the file by its path from the repository root:

Message: `examples/recipes/012-package-manifest-and-import/app/main.wrong.expected_err`
```
error[E1501]: `secret` is not exposed by package `lib` (used from package `app`) at line 5 of examples/recipes/012-package-manifest-and-import/app/main.wrong.cm
```

## Fix

Call a function that `lib` exposes, or add the name to `exposes` in `lib/caiman.toml` if `app` really needs it:

Fix diff: `wrong` to `right`
```
--- wrong
+++ right
@@ -2,5 +2,5 @@
 import lib.lib;
 
 pub fn main() {
-    print("double", secret(21));
+    print("double", double(21));
 }
```

## See also

- [Packages (caiman.toml)](../spec/LANGUAGE_GUIDE.md) (guide section 15)
