// area: os/macos: the files of the macos platform, in order (build.rs reads the #include lines)
// cpu and counters are the portable platform's files until macos has its own (ARMv8 CRC-32C).
#include "sys.h"
#include "io.h"
#include "reactor.h"
#include "../portable/cpu.h"
#include "../portable/counters.h"
