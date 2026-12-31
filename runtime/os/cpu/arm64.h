#ifndef CAIMAN_RUNTIME_OS_CPU_ARM64_H
#define CAIMAN_RUNTIME_OS_CPU_ARM64_H

/* ARM64 CRC-32C: RT_OS_CRC32C_HW stays undefined in P3 per PRIORITIES P3 reopen rule (table fallback). */
static inline int rt_os_cpu_has_crc32c(void) { return 0; }

#endif /* CAIMAN_RUNTIME_OS_CPU_ARM64_H */
