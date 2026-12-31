// K0 deep, plain C twin. Args: n. The C stack (8 MiB by default) holds about 100,000 frames at -O0 and is often turned into a loop at -O2.
// Built with -O2 -fno-optimize-sibling-calls -fno-tree-... off: see run_k0.py (the recursion must stay a recursion to be comparable).
#include <stdio.h>
#include <stdlib.h>
__attribute__((noinline)) static long sum(long n) { return n == 0 ? 0 : n + sum(n - 1); }
int main(int c, char** v) { printf("chk 1 %020ld\n", sum(c > 1 ? atol(v[1]) : 1000000)); return 0; }
