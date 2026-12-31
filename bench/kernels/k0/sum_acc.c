// K0 sum_acc, plain C twin (lane 065). Self tail recursion. Args: n (default 10000000). Built with -O2.
#include <stdio.h>
#include <stdlib.h>
static long sum_acc(long n, long acc) { return n == 0 ? acc : sum_acc(n - 1, acc + n); }
int main(int c, char** v) {
    long n = c > 1 ? atol(v[1]) : 10000000;
    printf("chk 1 %020ld\n", sum_acc(n, 0));
    return 0;
}
