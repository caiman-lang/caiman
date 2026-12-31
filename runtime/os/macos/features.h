// area: os/macos: feature macros, included before any system header (see runtime/rt_os.h)
// Part of the embedded C runtime when the platform is macos. Lines starting with // are not embedded.
// POSIX.1-2008 names plus the Darwin ones: strict _POSIX_C_SOURCE alone hides flock, LOCK_* and INADDR_LOOPBACK on macOS.
#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif
#ifndef _DARWIN_C_SOURCE
#define _DARWIN_C_SOURCE 1
#endif
// clang, the macOS compiler, differs from gcc in two warnings the runtime text meets in every build: it does not know the
// gcc-only groups the runtime silences by name (-Wstringop-overflow), and it reports each unused static inline function of
// the one emitted file and each file-scope variable that is set but never read (LLVM 23), which gcc never does. It also
// reports by default two things gcc does not report without -Wall: a comparison of a value with itself (-Wtautological-compare:
// the emitted C repeats a user `x == x`, valid Caiman, and a MIR temporary can compare with itself) and a non-void function
// that falls off its end (-Wreturn-type).
// Every C build of the macos text gets these lines first, so -Werror builds see what they see with gcc on Linux.
#ifdef __clang__
#pragma clang diagnostic ignored "-Wunknown-warning-option"
#pragma clang diagnostic ignored "-Wunused-function"
#pragma clang diagnostic ignored "-Wunused-but-set-global"
#pragma clang diagnostic ignored "-Wtautological-compare"
#pragma clang diagnostic ignored "-Wreturn-type"
#endif
// RT_OS_TAILFN: the compiler puts it on the prototype of a function that holds a musttail call. It stops clang from
// turning the calls made inside that function into tail calls, so only the musttail ones reuse the frame. It has to sit
// on the prototype: clang ignores it on a definition that follows a use.
#ifdef __clang__
#define RT_OS_TAILFN __attribute__((disable_tail_calls))
#else
#define RT_OS_TAILFN
#endif
