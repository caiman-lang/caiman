/* Lane 285 C3: instructions of one rt_frame_alloc + rt_frame_free round trip of the runtime's frame pool (runtime/rt_alloc.h),
   the frame of a warm size class, as the generated code calls it (`fN_new` allocates with its zeroed range, the caller frees).
   Build: gcc -O2 -DFP_SIZE=120 -DFP_ZN=16 -o scratch/fp285 bench/primitives/frame_pool_285.c   (the frame size and the zeroed
          length are compile-time constants, as `sizeof(X_frame)` and the zeroed range are in a generated `X_new`)
   Run:   perf stat -x, -e instructions:u scratch/fp285 N   for N = 0 and N = 10000000; (I(N) - I(0)) / N is the round
   trip plus the loop (one increment, one compare, one branch: about 3 instructions, not subtracted). The runtime is included
   whole through the C test harness (runtime/tests/harness.h), so the functions are the ones a program gets, inlined the same
   way into a caller in the same unit. The free is rt_frame_free_n with the constant size, as a caller frees its callee
   (cgen.rs call_user); -DFP_GENERIC measures the generic rt_frame_free that reads the size word (the free before lane 285). */
#include "../../runtime/tests/harness.h"
#ifndef FP_SIZE
#define FP_SIZE 120
#endif
#ifndef FP_ZN
#define FP_ZN 16
#endif

int main(int argc, char** argv) {
    long n = argc > 1 ? atol(argv[1]) : 0;
    const size_t size = FP_SIZE, zn = FP_ZN;
    long i;
    /* Warm the class once: the first allocation is the pool miss (malloc). */
    rt_frame_free((rt_fhdr*)rt_frame_alloc(size, 0, zn));
    for (i = 0; i < n; i++) {
        rt_fhdr* f = (rt_fhdr*)rt_frame_alloc(size, 0, zn);
        __asm__ volatile("" : : "r"(f) : "memory");
#ifdef FP_GENERIC
        rt_frame_free(f);
#else
        rt_frame_free_n(f, size);
#endif
    }
    printf("frames_alloc=%llu frames_pooled=%llu\n", (unsigned long long)rt_st_site[RT_SITE_FRAME], (unsigned long long)rt_st_frames_pooled);
    return 0;
}
