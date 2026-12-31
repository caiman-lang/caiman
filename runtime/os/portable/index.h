// area: os/portable: the files of the portable platform, in order (build.rs reads the #include lines)
#ifdef RT_OS_COMPLETION
#  include "../compat.h"
#  include "../os.h"
#  include "../slot_table.h"
#  include "../cpu/generic.h"
#  include "poll.h"
#else
#include "sys.h"
#include "io.h"
#include "reactor.h"
#include "cpu.h"
#include "counters.h"
#endif
