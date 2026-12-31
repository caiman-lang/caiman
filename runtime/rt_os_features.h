// area: rt_os selector 1 of 2: feature macros of the platform, before any system header
// Direct C builds (the runtime unit tests) get linux unless -DRT_OS_PORTABLE or -DRT_OS_MACOS. build.rs does not read this file: it
// embeds os/<platform>/features.h for the platform it builds (linux, portable and macos, three texts).
#if defined(RT_OS_PORTABLE)
#include "os/portable/features.h"
#elif defined(RT_OS_MACOS)
#include "os/macos/features.h"
#else
#include "os/linux/features.h"
#endif
