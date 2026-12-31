// area: os/portable: feature macros, included before any system header (see runtime/rt_os.h)
// Part of the embedded C runtime when the platform is portable. Lines starting with // are not embedded.
// Strict POSIX.1-2008 only: no _GNU_SOURCE, so a call that is not in the standard does not compile here.
#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif
#if defined(__APPLE__) && !defined(_DARWIN_C_SOURCE)
// macOS hides flock, LOCK_EX, LOCK_NB and INADDR_LOOPBACK under strict _POSIX_C_SOURCE (lane 812, B-2109); this
// declares them next to the POSIX names. Other hosts do not see this block, so Linux stays strict POSIX.1-2008.
#define _DARWIN_C_SOURCE
#endif
#ifdef RT_OS_COMPLETION
#define RT_OS_COMPLETION_PORTABLE 1
#endif
