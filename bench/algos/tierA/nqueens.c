// Tier A nqueens, plain C twin (gcc -O2). Args: n
#include <stdio.h>
#include <stdlib.h>
static long place(long all, long cols, long d1, long d2) {
    if (cols == all) return 1;
    long avail = all & ~(cols | d1 | d2), count = 0;
    while (avail != 0) {
        long bit = avail & (0 - avail);
        avail ^= bit;
        count += place(all, cols | bit, ((d1 | bit) << 1) & all, (d2 | bit) >> 1);
    }
    return count;
}
int main(int c, char** v) {
    long n = c > 1 ? atol(v[1]) : 13;
    printf("chk 1 %020ld\n", place((1L << n) - 1, 0, 0, 0));
    return 0;
}
