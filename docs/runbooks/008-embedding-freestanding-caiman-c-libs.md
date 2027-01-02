# Embedding freestanding Caiman C libraries

Status: current
Area: operations
Covers: prototype/src/sdk_new.rs, prototype/src/cgen.rs, prototype/src/cgen_mir.rs, prototype/tests/export_c_lib.rs, docs/spec/STD_EXPORT_C_LIB.md, docs/design/FFI_DESIGN.md

Build a C11 library from Caiman and link it into a C host. `@export(symbol: "...")` marks a `pub fn` for the C ABI; `caiman build --emit-c-lib` writes one self-contained translation unit with the runtime embedded plus a header, and the host calls `cm_runtime_init` once before the first exported call.

## When to use

- A hot kernel must be called from a C, C++ or other native host without shipping a Caiman toolchain.
- A service is being split so that one part stays in Caiman and the rest does not.
- A library must be versioned and shipped as an archive with a header.

## Preconditions

- A C11 compiler and `ar` on the build host.
- The exported functions have empty effects, no type parameters and an explicit return type.
- The host treats the library as single-threaded: the runtime state is process-global on this version.

## Steps

### 1. Write the exports

<!-- caiman-check: run $CAIMAN check $PROG -->
```caiman
@export(symbol: "cm_add")
pub fn add(a: Int, b: Int): Int {
    a + b
}

@export(symbol: "cm_checksum")
pub fn checksum(n: Int): Int {
    var total = 0;
    var i = 0;
    while i < n {
        total = total + i;
        i = i + 1;
    }
    total
}
```

The rules the compiler enforces:

- `@export(symbol: "<c_ident>")` needs one named argument, a valid ASCII C identifier, unique in the program, and not starting with `rt_` or `cm_runtime` and not equal to `main` (`E0707`).
- The function must be `pub fn`, with no type parameters, an explicit return type and empty effects. A declared or inferred effect is `E1505`.
- Parameters are scalars by value (`Int` is `int64_t`, `Float` is `double`, `Bool` is `bool`), or a length-paired view: `borrow Bytes` is `(const uint8_t* p, size_t p_n)`, `borrow Str` is `(const char* p, size_t p_n)`, `var Bytes` is `(uint8_t* p, size_t p_n)`, and `borrow`/`var Slice[Float]` and `borrow`/`var Slice[Int]` are `(const) double*` and `(const) int64_t*` with a length.
- Returns are scalars or `Unit`. Structs, enums, `Vec`, `Option`, `Result`, handles, `dyn Trait` and `Slice[T]` are refused (`E1505`), and an arena annotation on a slice parameter is `E0203`.
- A program with no `@export` is refused by the library build, and the message names the file.

An effectful export is refused:

<!-- caiman-check: fail E1505 $CAIMAN check $PROG -->
```caiman
@export(symbol: "cm_bad")
pub fn bad(a: Int): Int with Clock {
    a
}
```

### 2. Scaffold, check and test

```bash
export CARGO_BUILD_JOBS=3 RUST_TEST_THREADS=3
caiman new scratch/clib --template c-lib
cd scratch/clib
caiman check --lint-deny src/lib.cm
caiman test --seed 42 src/lib.cm
```

The `c-lib` template writes `caiman.toml`, `src/lib.cm` (two exports, a `main` and one test) and a `README.md`. Because the file also has a `main`, the same source runs on the interpreter for a smoke test.

### 3. Emit the C and the header

```bash
caiman build --release --emit-c-lib --out-dir build src/lib.cm
```

This writes `build/lib.c` and `build/lib.h`; it writes no archive. `caiman build --lib --out-dir build src/lib.cm` writes the same two files plus a shared object `lib<stem>.so`, and `caiman-proto --emit-lib src/lib.cm --out-dir build` does the same from the compiler binary.

The header of the template library is:

```text
#ifndef LIB_H
#define LIB_H

#include <stdint.h>
#include <stddef.h>
#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

void cm_runtime_init(void);
void cm_runtime_shutdown(void);
int64_t clib_add(int64_t a, int64_t b);
int64_t clib_hash_text(const char* s, size_t s_n);

#ifdef __cplusplus
}
#endif

#endif /* LIB_H */
```

The generated C defines no `main`, marks the exported symbols with `CM_EXPORT_VIS`, and keeps the internal `__cm_impl_*` helpers out of the exported set.

### 4. Archive it and link a host

`host.c`, in the project directory:

```text
#include "lib.h"
#include <stdio.h>

int main(void) {
    cm_runtime_init();
    printf("add=%lld\n", (long long)clib_add(20, 22));
    const char* text = "abc";
    printf("hash=%lld\n", (long long)clib_hash_text(text, 3));
    cm_runtime_shutdown();
    return 0;
}
```

```bash
cc -std=c11 -O2 -c build/lib.c -o build/lib.o
ar rcs build/libclib.a build/lib.o
cc -std=c11 -O2 -Ibuild host.c build/libclib.a -o build/host
./build/host
```

Verified on this revision with GCC 16.2.1: the host prints `add=42` and `hash=3218236997021831387` and exits 0. The emitted C includes the platform C library headers, so the archive links against libc; nothing from a Caiman installation is needed at run time.

## Verify

- `caiman check --lint-deny src/lib.cm` exits 0 and the library build names no missing export.
- `nm -D --defined-only` on the shared object lists `cm_runtime_init`, `cm_runtime_shutdown` and the exported symbols, and lists neither `main` nor `__cm_impl_*`.
- The host program prints the expected values and exits 0.
- A symbol collision, a reserved symbol or an effectful export fails at compile time with `E0707` or `E1505`, not at link time.

## Rollback

- The library is a build artefact: delete `build/` and the archive to undo it.
- To keep the same header while changing an implementation, keep the `symbol:` names and the parameter shapes; a changed shape is a new ABI and needs a new symbol.

## Not on this version

- No archive is emitted: `caiman build --emit-c-lib` writes `.c` and `.h`, and `ar` builds the `.a`.
- No host examples for Go, Swift, Kotlin/NDK or Python exist in the repository; only the C host above was built and run here.
- No thread-safe library initialisation, no recoverable error seam and no zero-copy view marshalling: the runtime state is process-global and a run-time stop ends the process.
- No `@export` for effectful or generic functions, and no structs, enums, `Option`, `Result`, `Vec` or handles across the boundary.

## See also

- [`@export`, `--emit-lib` and `--emit-c-lib`](../spec/STD_EXPORT_C_LIB.md)
- [FFI design](../design/FFI_DESIGN.md)
