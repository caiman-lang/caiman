#ifndef CAIMAN_RUNTIME_OS_COMPAT_H
#define CAIMAN_RUNTIME_OS_COMPAT_H

/* Pure compiler/C11 compatibility macros (zero OS headers). */

#if defined(__clang__) && defined(__has_attribute)
#  if __has_attribute(disable_tail_calls)
#    define RT_OS_TAILFN __attribute__((disable_tail_calls))
#  else
#    define RT_OS_TAILFN
#  endif
#else
#  define RT_OS_TAILFN
#endif

#define RT_OS_INLINE static inline

#if defined(__GNUC__) || defined(__clang__)
#  define RT_OS_ALWAYS_INLINE static inline __attribute__((always_inline))
#  define RT_OS_NOINLINE __attribute__((noinline))
#  define RT_OS_LIKELY(x) __builtin_expect(!!(x), 1)
#  define RT_OS_UNLIKELY(x) __builtin_expect(!!(x), 0)
#else
#  define RT_OS_ALWAYS_INLINE static inline
#  define RT_OS_NOINLINE
#  define RT_OS_LIKELY(x) (x)
#  define RT_OS_UNLIKELY(x) (x)
#endif

#if defined(__clang__)
#  define RT_OS_UNROLL4 _Pragma("clang loop unroll_count(4)")
#elif defined(__GNUC__)
#  define RT_OS_UNROLL4 _Pragma("GCC unroll 4")
#else
#  define RT_OS_UNROLL4
#endif

#endif /* CAIMAN_RUNTIME_OS_COMPAT_H */
