// K0 fib, plain C twin (gcc -O2). Args: n
#include <stdio.h>
#include <stdlib.h>
static long fib(long n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); }
int main(int c, char** v) { printf("chk 1 %020ld\n", fib(c > 1 ? atol(v[1]) : 32)); return 0; }
