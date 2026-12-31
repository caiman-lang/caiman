#ifndef CAIMAN_RUNTIME_OS_CPU_GENERIC_H
#define CAIMAN_RUNTIME_OS_CPU_GENERIC_H

/* Generic CPU feature code: RT_OS_CRC32C_HW stays undefined, so rt_crc.h uses the slicing-by-8 table. */
static inline int rt_os_cpu_has_crc32c(void) { return 0; }

#endif /* CAIMAN_RUNTIME_OS_CPU_GENERIC_H */
