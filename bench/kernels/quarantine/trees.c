// K0 binary trees, plain C twin (lane 065, notes only). Depth D from argv (default 16). Leaf = NULL; nodes malloc'd and freed.
#include <stdio.h>
#include <stdlib.h>
typedef struct T { struct T *l, *r; long v; } T;
static T* build(long d) {
    if (d == 0) return NULL;
    T* t = malloc(sizeof *t);
    t->l = build(d - 1); t->v = d; t->r = build(d - 1);
    return t;
}
static long sum(T* t) { return t ? sum(t->l) + t->v + sum(t->r) : 0; }
static void drop(T* t) { if (t) { drop(t->l); drop(t->r); free(t); } }
int main(int c, char** v) {
    long d = c > 1 ? atol(v[1]) : 16;
    T* t = build(d);
    printf("chk 1 %020ld\n", sum(t));
    drop(t);
    return 0;
}
