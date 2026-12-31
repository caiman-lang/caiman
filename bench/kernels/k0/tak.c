// K0 tak, plain C twin (lane 065). Args: x y z (default 18 12 6). Built with -O2 (tools/cflags.py).
#include <stdio.h>
#include <stdlib.h>
static long tak(long x, long y, long z) { return y < x ? tak(tak(x - 1, y, z), tak(y - 1, z, x), tak(z - 1, x, y)) : z; }
int main(int c, char** v) {
    long x = c > 1 ? atol(v[1]) : 18, y = c > 2 ? atol(v[2]) : 12, z = c > 3 ? atol(v[3]) : 6;
    printf("chk 1 %020ld\n", tak(x, y, z));
    return 0;
}
