// Tier A collatz, plain C twin (gcc -O2). Args: n
#include <stdio.h>
#include <stdlib.h>
int main(int c, char** v) {
    long n = c > 1 ? atol(v[1]) : 300000, best = 0, bs = 0;
    for (long i = 1; i < n; i++) {
        long x = i, steps = 0;
        while (x != 1) { x = (x % 2 == 0) ? x / 2 : 3 * x + 1; steps++; }
        if (steps > best) { best = steps; bs = i; }
    }
    printf("chk 1 %020ld\n", best * 10000000 + bs);
    return 0;
}
