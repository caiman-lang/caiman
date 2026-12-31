// area: types, includes, enums: shared by every area
// Part of the embedded C runtime (runtime/rt.h lists the order). Lines starting with // are not embedded.
/* caiman C backend: generated file. The runtime mirrors prototype/src/interp.rs. */
#include <stdint.h>
#include <stddef.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <setjmp.h>

typedef unsigned char rt_unit;
/* The count header of a heap block (VALUE_LAYOUT L1, L2): word 0 is a 32-bit count and 32-bit flags, word 1 points at the
   type's descriptor. Flag bit 0 is the shared bit (counts are atomic from then on), bit 1 the immortal bit (never counted, never
   freed: a pinned Str, a static nullary variant). Its functions are in rt_hdr.h; the counted nodes of a recursive group
   (rt_rc.h) and a heap Str share it. */
#pragma GCC diagnostic ignored "-Wattributes"
typedef struct rt_desc { const char* name; size_t size; void (*drop)(void* node, void** wl); void (*share)(void* node, void*** stk, size_t* n, size_t* cap); } rt_desc;
typedef struct rt_hdr { uint32_t count; uint32_t flags; const rt_desc* desc; } rt_hdr;
enum { RT_F_SHARED = 1, RT_F_IMMORTAL = 2 };
/* A Str is text and a count header: `h` is NULL for a literal, argv text or any other static text, and for a view into other
   text; a heap Str is a block (header, then the text) that `h` points at. A compound literal (rt_str){ p, n } is static text. */
typedef struct { const char* p; size_t n; rt_hdr* h; } rt_str;
typedef struct { uint8_t* p; int64_t n; } rt_bytes;
#ifdef RT_PROFILER
typedef struct rt_fhdr { int fn; int state; void* ret; size_t retsz; struct rt_fhdr* child; int prun; } rt_fhdr;
#else
typedef struct rt_fhdr { int fn; int state; void* ret; size_t retsz; struct rt_fhdr* child; } rt_fhdr;
#endif
typedef struct { char* p; size_t n; size_t cap; } rt_buf;

enum { RT_RET = 0, RT_CALL = 1, RT_SUSP = 2, RT_UNWOUND = 3 };
enum { POL_BLOCK = 0, POL_DROPNEWEST = 1, POL_DROPOLDEST = 2, POL_FAIL = 3 };
enum { ST_READY, ST_WSEND, ST_WRECV, ST_WJOIN, ST_WRACE, ST_WALL, ST_WFD, ST_DONE };
enum { STEP_SUSPENDED = 0, STEP_FINISHED = 1 };

int rt_step_dispatch(rt_fhdr* h);
void rt_frame_drop(rt_fhdr* h);
void rt_frame_enter(rt_fhdr* h); /* lane 522: registers a never-stepped frame's resource parameters for unwinding */

