// area: os/cpu_x86: CPU feature detection and the CRC-32C instruction (x86-64, GCC or Clang; any OS)
// Part of the embedded C runtime when a platform lists it. Lines starting with // are not embedded.
#if defined(__x86_64__) && defined(__GNUC__) && defined(__BYTE_ORDER__) && __BYTE_ORDER__ == __ORDER_LITTLE_ENDIAN__
#include <nmmintrin.h>
/* Defined only where a hardware CRC-32C exists: the runtime then picks it at start-up when rt_os_cpu_has_crc32c says
   the CPU has it, and uses the table otherwise. */
#define RT_OS_CRC32C_HW 1
#define RT_OS_CRC32C_TARGET __attribute__((target("sse4.2")))
// core: id=runtime.cpu_x86.rt_os_cpu_has_crc32c cost=O1 alloc=no syscalls=0 hot=none tune=none
static inline int rt_os_cpu_has_crc32c(void) {
    __builtin_cpu_init();
    return __builtin_cpu_supports("sse4.2");
}
/* One step of the CRC-32C state over 8 bytes, or over 1 byte. Must be called from a function marked RT_OS_CRC32C_TARGET. */
RT_OS_CRC32C_TARGET static inline __attribute__((always_inline)) uint64_t rt_os_crc32c_u64(uint64_t c, uint64_t v) { return _mm_crc32_u64(c, v); }
RT_OS_CRC32C_TARGET static inline __attribute__((always_inline)) uint32_t rt_os_crc32c_u8(uint32_t c, uint8_t v) { return _mm_crc32_u8(c, v); }
#endif
