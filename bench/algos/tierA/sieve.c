// Tier A sieve, plain C twin (gcc -O2). Args: n
#include <stdio.h>
#include <stdlib.h>
int main(int c, char** v) {
    long n = c > 1 ? atol(v[1]) : 5000000, count = 0;
    unsigned char* f = calloc(n, 1);
    for (long i = 2; i < n; i++) {
        if (f[i] == 0) {
            count++;
            for (long j = i * i; j < n; j += i) f[j] = 1;
        }
    }
    printf("chk 1 %020ld\n", count);
    return 0;
}
