/* B-2124: cgen.rs emits `long` for C `long` bindings (such as `ldiv`), so no macOS macro wrapper is needed. */
#include_next <stdlib.h>
