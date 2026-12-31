#ifndef CAIMAN_RUNTIME_OS_CPU_X86_H
#define CAIMAN_RUNTIME_OS_CPU_X86_H

/* CPU feature detection and hardware CRC-32C instructions (x86-64, GCC or Clang). */
#if defined(__x86_64__) && defined(__GNUC__) && defined(__BYTE_ORDER__) && __BYTE_ORDER__ == __ORDER_LITTLE_ENDIAN__
#include <nmmintrin.h>
#define RT_OS_CRC32C_HW 1
#define RT_OS_CRC32C_TARGET __attribute__((target("sse4.2")))

static inline int
rt_os_cpu_has_crc32c(void) {
    __builtin_cpu_init();
    return __builtin_cpu_supports("sse4.2");
}

RT_OS_CRC32C_TARGET static inline __attribute__((always_inline)) uint64_t rt_os_crc32c_u64(uint64_t c, uint64_t v) { return _mm_crc32_u64(c, v); }
RT_OS_CRC32C_TARGET static inline __attribute__((always_inline)) uint32_t rt_os_crc32c_u8(uint32_t c, uint8_t v) { return _mm_crc32_u8(c, v); }
#else
static inline int rt_os_cpu_has_crc32c(void) { return 0; }
#endif

#endif /* CAIMAN_RUNTIME_OS_CPU_X86_H */
