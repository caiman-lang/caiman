/* Lane 375 (DECISIONS 117.375, B-1095): reads one byte of the data block of a live buffer. The caller passes the capacity of its
   own live buffer, so the read stays inside the block the runtime allocated for it. The block is never a freed one: a freed block
   is the allocator's again and this shim must not be called on one. It writes nothing and keeps no pointer. */
#include <stddef.h>
#include <stdint.h>

int64_t cm_peek(const uint8_t *p, size_t n, int64_t cap, int64_t i) {
    (void)n; /* the filled length: the capacity, not the length, bounds the read */
    if (p == NULL || i < 0 || i >= cap) return -1;
    return ((const volatile uint8_t *)p)[i];
}
