/* Test program for tools/test_prof.py: an ELF with .symtab for `prof.py resolve`.
 * The Caiman step symbol is demo_run_step; leafhelper is a runtime helper; demo_plain is a plain function. */
#include <stdio.h>

volatile char rt_prof_anchor[16];

__attribute__((noinline)) int leafhelper(int x) { return x * 3 + 1; }
__attribute__((noinline)) int demo_plain(int x) { return leafhelper(x) + 1; }
/* a frame constructor: the resolver names it demo.plain:new (lane 024, constructor entries) */
__attribute__((noinline)) int demo_plain_new(int x) { return x + 5; }
__attribute__((noinline)) int demo_run_step(int x) { return demo_plain(x) + 2; }
__attribute__((noinline)) int demo_main(int x) { return demo_run_step(x); }

int main(int argc, char **argv) {
    (void)argv;
    rt_prof_anchor[0] = 1;
    printf("%d\n", demo_main(argc));
    return 0;
}
