// K0 ack, plain C twin. Args: n (ack(3, n)). Needs a larger stack only for big n.
#include <stdio.h>
#include <stdlib.h>
static long ack(long m, long n) { return m == 0 ? n + 1 : n == 0 ? ack(m - 1, 1) : ack(m - 1, ack(m, n - 1)); }
int main(int c, char** v) { printf("chk 1 %020ld\n", ack(3, c > 1 ? atol(v[1]) : 9)); return 0; }
