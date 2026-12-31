#define _POSIX_C_SOURCE 200809L
#include <stddef.h>
#include <stdint.h>
#include <time.h>

int64_t cm_fill_after(uint8_t *p, size_t n, uint32_t us) {
    if (us > 0) {
        struct timespec ts;
        ts.tv_sec = (time_t)(us / 1000000u);
        ts.tv_nsec = (long)(us % 1000000u) * 1000L;
        while (nanosleep(&ts, &ts) == -1) {}
    }
    for (size_t i = 0; i < n; i++) {
        p[i] = 90;
    }
    return (int64_t)n;
}
