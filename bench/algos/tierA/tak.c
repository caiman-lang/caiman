// Tier A tak, plain C twin (gcc -O2). Args: x y
#include <stdio.h>
#include <stdlib.h>
static long tak(long x, long y, long z) { return y < x ? tak(tak(x - 1, y, z), tak(y - 1, z, x), tak(z - 1, x, y)) : z; }
int main(int c, char** v) {
    long x = c > 2 ? atol(v[1]) : 18, y = c > 2 ? atol(v[2]) : 12, s = 0;
    for (long z = 2; z < 6; z++) s += tak(x, y, z);
    printf("chk 1 %020ld\n", s);
    return 0;
}
