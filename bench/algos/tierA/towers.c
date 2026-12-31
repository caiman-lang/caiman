// Tier A towers, plain C twin (gcc -O2). Args: n
#include <stdio.h>
#include <stdlib.h>
static long move_disks(long n, long from, long to, long via) {
    if (n == 0) return 0;
    return move_disks(n - 1, from, via, to) + (from * 3 + to) + move_disks(n - 1, via, to, from);
}
int main(int c, char** v) {
    printf("chk 1 %020ld\n", move_disks(c > 1 ? atol(v[1]) : 25, 0, 1, 2));
    return 0;
}
