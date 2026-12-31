// Tier A permute, plain C twin (gcc -O2). Args: n
#include <stdio.h>
#include <stdlib.h>
static long N = 10;
static unsigned char a[32];
static void swap(long i, long j) { unsigned char t = a[i]; a[i] = a[j]; a[j] = t; }
static long permute(long k) {
    if (k == N - 1) return (long)a[0] * 31 + a[N - 1];
    long sum = 0;
    for (long i = k; i < N; i++) { swap(k, i); sum += permute(k + 1); swap(k, i); }
    return sum;
}
int main(int c, char** v) {
    if (c > 1) N = atol(v[1]);
    for (long i = 0; i < N; i++) a[i] = i + 1;
    printf("chk 1 %020ld\n", permute(0));
    return 0;
}
