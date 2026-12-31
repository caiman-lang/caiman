/* Lane 302 (B-856): the C half of the package `ffi_link`; the test and bench runners must link this file. */
#include <stdint.h>

int64_t cm_mix(int64_t a, int64_t b) {
    return a * 3 + b;
}
