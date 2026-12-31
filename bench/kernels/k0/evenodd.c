// K0 even/odd, plain C twin (lane 065). Mutual tail calls. Args: n (default 10000000). Built with -O2 (release only: the
// -O0 build is not a twin run, the bar is about the Caiman build).
#include <stdio.h>
#include <stdlib.h>
static int is_odd(long n);
static int is_even(long n) { return n == 0 ? 1 : is_odd(n - 1); }
static int is_odd(long n) { return n == 0 ? 0 : is_even(n - 1); }
int main(int c, char** v) {
    long n = c > 1 ? atol(v[1]) : 10000000;
    printf("chk 1 %020d\n", is_even(n));
    return 0;
}
