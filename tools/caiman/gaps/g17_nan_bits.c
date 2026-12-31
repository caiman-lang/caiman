// gap g17 (B-1013, lane 426): NaN bits on this host, C side. Not run by test_gaps.py (it globs g*.cm only); see docs/design/FLOAT_BITS.md.
// Build and run: gcc -O0 g17_nan_bits.c -o /tmp/g17c0 -lm && /tmp/g17c0   (and -O2); one line per expression: `N name 16-hex-digit bits`.
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

static void show(int n, const char *name, double x) {
    uint64_t b;
    memcpy(&b, &x, sizeof b);
    printf("%d %s %016llx\n", n, name, (unsigned long long)b);
}

int main(void) {
    volatile double vz = 0.0;
    volatile double vm = -1.0;
    show(1, "0.0/0.0 constant", 0.0 / 0.0);
    show(2, "0.0/0.0 volatile zero", 0.0 / vz);
    show(3, "-(0.0/0.0) constant", -(0.0 / 0.0));
    show(4, "inf-inf constant", __builtin_inf() - __builtin_inf());
    show(5, "sqrt(-1.0)", sqrt(vm));
    show(6, "library nan(\"\")", nan(""));
    return 0;
}
