/* B-2124: cgen.rs emits `unsigned long` for C `uLong` bindings (such as `crc32_z`), so no macOS macro wrapper is needed. */
#include_next <zlib.h>
