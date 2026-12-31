/* Lane 221 (DECISIONS 116.183; docs/design/FFI_DESIGN.md sections 4 and 13): glibc declares
   ssize_t getrandom(void *, size_t, unsigned int), which the F1 prototype of a `var Bytes` buffer
   (uint8_t *, size_t) cannot match under sys/random.h, so the package calls getrandom through this shim. */
#include <stddef.h>
#include <stdint.h>
#include <sys/random.h>
#ifdef __APPLE__
#include <unistd.h>
#endif

#ifdef __APPLE__
/* macOS has no getrandom(); getentropy() fills at most 256 bytes per call, so fill in chunks. flags is unused. */
int64_t cm_getrandom(uint8_t *buf, size_t len, uint32_t flags) {
    (void)flags;
    size_t done = 0;
    while (done < len) {
        size_t n = len - done > 256 ? 256 : len - done;
        if (getentropy(buf + done, n) != 0) {
            return -1;
        }
        done += n;
    }
    return (int64_t)len;
}
#else
int64_t cm_getrandom(uint8_t *buf, size_t len, uint32_t flags) {
    return (int64_t)getrandom(buf, len, flags);
}
#endif
