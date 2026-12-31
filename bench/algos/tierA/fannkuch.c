// Tier A fannkuch, plain C twin (gcc -O2), fannkuch-redux from its public description. Args: n
#include <stdio.h>
#include <stdlib.h>
int main(int c, char** v) {
    int n = c > 1 ? atoi(v[1]) : 10;
    int perm1[32], perm[32], count[32];
    for (int i = 0; i < n; i++) { perm1[i] = i; count[i] = 0; }
    long maxflips = 0, checksum = 0, perm_count = 0;
    int r = n;
    for (;;) {
        while (r != 1) { count[r - 1] = r; r--; }
        for (int i = 0; i < n; i++) perm[i] = perm1[i];
        long f = 0;
        int first = perm[0];
        while (first != 0) {
            for (int lo = 0, hi = first; lo < hi; lo++, hi--) { int t = perm[lo]; perm[lo] = perm[hi]; perm[hi] = t; }
            f++;
            first = perm[0];
        }
        if (f > maxflips) maxflips = f;
        checksum += (perm_count % 2 == 0) ? f : -f;
        for (;;) {
            if (r == n) { printf("chk 1 %020ld\n", checksum * 100 + maxflips); return 0; }
            int p0 = perm1[0];
            for (int j = 0; j < r; j++) perm1[j] = perm1[j + 1];
            perm1[r] = p0;
            if (--count[r] > 0) break;
            r++;
        }
        perm_count++;
    }
}
