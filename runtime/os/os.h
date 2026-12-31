#ifndef CAIMAN_RUNTIME_OS_H
#define CAIMAN_RUNTIME_OS_H

/* Pure C11 types only: zero OS headers (#include <sys/...>, <windows.h>, <errno.h>) may appear here. */
#include <stddef.h>
#include <stdint.h>
#include <stdbool.h>

/* ---- 1. Core handles, deadlines, and canonical error codes ---- */

/* 64-bit generation-tagged handle: ((int64_t)(gen & 0x7fffffffu) << 32) | (int64_t)slot.
   Bit 63 is always 0 for valid handles, matching Caiman Int resource representation. */
typedef int64_t rt_os_handle;
#define RT_OS_INVALID_HANDLE ((rt_os_handle)-1)

static inline uint32_t rt_os_handle_slot(rt_os_handle h) { return (uint32_t)(uint64_t)h; }
static inline uint32_t rt_os_handle_gen(rt_os_handle h)  { return (uint32_t)((uint64_t)h >> 32); }
static inline rt_os_handle
rt_os_handle_pack(uint32_t gen, uint32_t slot) {
    return (rt_os_handle)(((uint64_t)(gen & 0x7fffffffu) << 32) | (uint64_t)slot);
}

/* Absolute monotonic deadline in nanoseconds from rt_os_monotonic_ns(); 0 means no deadline. */
typedef uint64_t rt_os_deadline_ns;
#define RT_OS_DEADLINE_NONE ((rt_os_deadline_ns)0)

/* Canonical platform-independent error enum (replaces direct errno / WSAGetLastError / GetLastError). */
typedef enum rt_os_err {
    RT_OS_OK               = 0,
    /* Transient / internal control codes */
    RT_OS_ERR_AGAIN        = 1,   /* EAGAIN / EWOULDBLOCK / WSAEWOULDBLOCK / ERROR_IO_PENDING */
    RT_OS_ERR_INTR         = 2,   /* EINTR / WSAEINTR */
    RT_OS_ERR_INPROGRESS   = 3,   /* EINPROGRESS / WSAEINPROGRESS */
    RT_OS_ERR_CANCELED     = 4,   /* ECANCELED / ERROR_OPERATION_ABORTED / WSA_OPERATION_ABORTED */
    RT_OS_ERR_NOTSUP       = 5,   /* ENOSYS / EOPNOTSUPP / ENOTSUP */
    /* Caiman IoError cause-mapped codes */
    RT_OS_ERR_NOT_FOUND    = 10,  /* ENOENT / ENOTDIR / ERROR_FILE_NOT_FOUND / ERROR_PATH_NOT_FOUND -> cause 1 */
    RT_OS_ERR_DENIED       = 11,  /* EACCES / EPERM / EROFS / EBADF / ERROR_ACCESS_DENIED -> cause 2 */
    RT_OS_ERR_CLOSED       = 12,  /* EPIPE / ECONNRESET / ENOTCONN / ERROR_BROKEN_PIPE / ERROR_NETNAME_DELETED -> cause 3 */
    RT_OS_ERR_TIMED_OUT    = 13,  /* ETIMEDOUT / WSAETIMEDOUT / WAIT_TIMEOUT -> cause 4 */
    /* Distinct Failed sub-codes (all map to IoError cause 0 = Failed; kept distinct for conform & diagnostics) */
    RT_OS_ERR_STALE        = 20,  /* closed or generation-mismatched rt_os_handle (DECISIONS 117.487) */
    RT_OS_ERR_EXIST        = 21,  /* EEXIST / ERROR_FILE_EXISTS / ERROR_ALREADY_EXISTS */
    RT_OS_ERR_ISDIR        = 22,  /* EISDIR */
    RT_OS_ERR_BUSY         = 23,  /* flock EWOULDBLOCK / ERROR_LOCK_VIOLATION / ERROR_SHARING_VIOLATION */
    RT_OS_ERR_ADDRINUSE    = 24,  /* EADDRINUSE / WSAEADDRINUSE */
    RT_OS_ERR_CONNREFUSED  = 25,  /* ECONNREFUSED / WSAECONNREFUSED */
    RT_OS_ERR_NAMETOOLONG  = 26,  /* ENAMETOOLONG / ERROR_FILENAME_EXCED_RANGE */
    RT_OS_ERR_INVALID      = 27,  /* embedded NUL, invalid UTF-8, port out of range, cross-parent rename, neg offset */
    RT_OS_ERR_NOMEM        = 28,  /* ENOMEM / EMFILE / ENFILE / WSAEMFILE */
    RT_OS_ERR_IO           = 29   /* EIO / any unmapped OS error */
} rt_os_err;

/* Maps canonical rt_os_err to Caiman IoError variant tag: 1 NotFound, 2 Denied, 3 Closed, 4 TimedOut, 0 Failed. */
static inline int
rt_os_err_cause(rt_os_err e) {
    switch (e) {
    case RT_OS_ERR_NOT_FOUND: return 1;
    case RT_OS_ERR_DENIED:    return 2;
    case RT_OS_ERR_CLOSED:    return 3;
    case RT_OS_ERR_TIMED_OUT: return 4;
    default:                  return 0;
    }
}

/* ---- 2. Operation kinds, lifecycle states, intrusive rt_os_op, and rt_os_cqe ---- */

typedef enum rt_os_op_kind {
    RT_OS_OP_NONE       = 0,
    RT_OS_OP_ACCEPT     = 1,
    RT_OS_OP_CONNECT    = 2,
    RT_OS_OP_RECV       = 3,
    RT_OS_OP_SEND       = 4,
    RT_OS_OP_SENDFILE   = 5,
    RT_OS_OP_PREAD      = 6,
    RT_OS_OP_PWRITE     = 7,
    RT_OS_OP_FSYNC      = 8,
    RT_OS_OP_TIMER      = 9,
    RT_OS_OP_STDIN_READ = 10
} rt_os_op_kind;

typedef enum rt_os_op_state {
    RT_OS_OP_ST_IDLE       = 0,
    RT_OS_OP_ST_SUBMITTED  = 1,
    RT_OS_OP_ST_CANCELLING = 2,
    RT_OS_OP_ST_COMPLETED  = 3,
    RT_OS_OP_ST_REAPED     = 4
} rt_os_op_state;

enum {
    RT_OS_CQE_F_NONE        = 0u,
    RT_OS_CQE_F_EOF         = 1u << 0, /* clean 0-byte EOF observed on stream/pipe */
    RT_OS_CQE_F_ZC_FALLBACK = 1u << 1  /* sendfile completed via user-space pread+send fallback */
};

typedef struct rt_os_cqe {
    uint64_t  user_data;  /* caller token from rt_os_op.user_data */
    int64_t   result;     /* >= 0 on success (byte count, new rt_os_handle, or 0); -1 on failure */
    rt_os_err err_code;   /* RT_OS_OK when result >= 0; canonical error otherwise */
    uint32_t  flags;      /* RT_OS_CQE_F_* bitmask */
} rt_os_cqe;

/* Intrusive 192-byte, 16-byte-aligned operation record embedded inline in rt_task (zero heap alloc per op). */
typedef struct rt_os_op {
    _Alignas(16) unsigned char backend_scratch[64]; /* offset   0..63  (64B: OVERLAPPED[0..31] + WSABUF[32..47] + scratch) */
    uint64_t          user_data;                    /* offset  64..71  (8B) */
    rt_os_handle      handle;                       /* offset  72..79  (8B) */
    rt_os_handle      aux_handle;                   /* offset  80..87  (8B: SENDFILE file handle, or ACCEPT/CONNECT pre-slot) */
    uint8_t           kind;                         /* offset  88      (1B: rt_os_op_kind) */
    uint8_t           state;                        /* offset  89      (1B: rt_os_op_state) */
    uint16_t          op_flags;                     /* offset  90..91  (2B) */
    int32_t           sys_extra;                    /* offset  92..95  (4B: extra syscalls for rt_st_sys accounting) */
    rt_os_deadline_ns deadline_ns;                  /* offset  96..103 (8B) */
    int64_t           result;                       /* offset 104..111 (8B) */
    uint32_t          err_code;                     /* offset 112..115 (4B: fixed-width rt_os_err, immune to -fshort-enums) */
    int32_t           raw_os_err;                   /* offset 116..119 (4B: raw errno / Win32 / -cqe->res for diagnostics) */
    uint32_t          cqe_flags;                    /* offset 120..123 (4B: RT_OS_CQE_F_* bitmask) */
    uint32_t          _pad0;                        /* offset 124..127 (4B: explicit pad aligning union u to offset 128) */
    union {                                         /* offset 128..191 (64B, 16-byte aligned, zero implicit struct padding) */
        struct { uint8_t* buf; size_t len; int64_t offset; }       io;
        struct { const uint8_t* buf; size_t len; int64_t offset; } wio;
        struct { int64_t offset; size_t len; size_t transferred; } sendfile;
        struct { uint32_t addr_be; uint16_t port; uint8_t sa[26]; } connect;
        struct { unsigned char addr_buf[64]; }                     accept; /* 2 * (sizeof(sockaddr_in) + 16) = 64B for AcceptEx */
    } u;
} rt_os_op;

_Static_assert(sizeof(rt_os_op) == 192, "rt_os_op must stay fixed at 192 bytes");
_Static_assert(_Alignof(rt_os_op) >= 16, "rt_os_op must stay 16-byte aligned for OVERLAPPED and uring tag bit");

/* Concrete struct rt_os_ring is defined by each backend header so one static instance lives in bss without malloc. */
typedef struct rt_os_ring rt_os_ring;

/* ---- 3. Ring lifecycle, wait, wake, and cancellation ---- */

static inline rt_os_err   rt_os_ring_init(rt_os_ring* ring, uint32_t capacity_hint);
static inline void        rt_os_ring_destroy(rt_os_ring* ring);
static inline const char* rt_os_backend_name(const rt_os_ring* ring);

/* Waits for >= 1 CQE or timeout_ns expiry (< 0 infinite, == 0 non-blocking poll, > 0 relative ns).
   Returns count of CQEs written to cqes_out[0..r) (>= 0), or -1 with *err_out set (e.g. RT_OS_ERR_INTR). */
static inline int
rt_os_ring_wait(rt_os_ring* ring, rt_os_cqe* cqes_out, uint32_t max_cqes, int64_t timeout_ns, rt_os_err* err_out);
static inline rt_os_err rt_os_ring_wake(rt_os_ring* ring);
static inline rt_os_err rt_os_op_cancel(rt_os_ring* ring, rt_os_op* op);

/* Validates handle generation in O(1) without a syscall (1 valid, 0 stale/invalid). */
static inline int       rt_os_handle_valid(rt_os_handle h);
static inline rt_os_err rt_os_close(rt_os_ring* ring, rt_os_handle h);

/* ---- 4. TCP, socket, stdin, and pipe operations ---- */

enum { RT_OS_SHUT_RD = 0, RT_OS_SHUT_WR = 1, RT_OS_SHUT_RDWR = 2 };

static inline rt_os_err rt_os_ip4_parse(const char* dotted_quad, uint32_t* addr_be_out);
static inline uint32_t  rt_os_ip4_loopback(void);

static inline rt_os_err
rt_os_tcp_listen(rt_os_ring* ring, uint32_t addr_be, uint16_t port, uint32_t backlog, rt_os_handle* listener_out);
static inline rt_os_err
rt_os_submit_accept(rt_os_ring* ring, rt_os_op* op, rt_os_handle listener, rt_os_deadline_ns deadline_ns, uint64_t user_data);
static inline rt_os_err
rt_os_submit_connect(rt_os_ring* ring, rt_os_op* op, uint32_t addr_be, uint16_t port, rt_os_deadline_ns deadline_ns, uint64_t user_data);
static inline rt_os_err
rt_os_submit_recv(rt_os_ring* ring, rt_os_op* op, rt_os_handle stream, uint8_t* buf, size_t len, rt_os_deadline_ns deadline_ns, uint64_t user_data);
static inline rt_os_err
rt_os_submit_send(rt_os_ring* ring, rt_os_op* op, rt_os_handle stream, const uint8_t* buf, size_t len, rt_os_deadline_ns deadline_ns, uint64_t user_data);
static inline rt_os_err
rt_os_submit_sendfile(rt_os_ring* ring, rt_os_op* op, rt_os_handle sock, rt_os_handle file, int64_t offset, size_t len, rt_os_deadline_ns deadline_ns, uint64_t user_data);
static inline rt_os_err rt_os_tcp_shutdown(rt_os_ring* ring, rt_os_handle stream, int how);
static inline rt_os_err rt_os_tcp_peer_ip4(rt_os_handle stream, int64_t* ip4_out);
static inline rt_os_err rt_os_tcp_local_port(rt_os_handle sock, int64_t* port_out);
static inline rt_os_err
rt_os_submit_stdin_read(rt_os_ring* ring, rt_os_op* op, uint8_t* buf, size_t len, rt_os_deadline_ns deadline_ns, uint64_t user_data);
static inline rt_os_err rt_os_pipe_pair(rt_os_ring* ring, rt_os_handle* read_out, rt_os_handle* write_out);

/* ---- 5. File and directory operations ---- */

enum {
    RT_OS_OPEN_APPEND      = 0,
    RT_OS_OPEN_CREATE      = 1,
    RT_OS_OPEN_READ        = 2,
    RT_OS_OPEN_WRITE_TRUNC = 3
};

#define RT_OS_OFFSET_APPEND ((int64_t)-1)

static inline rt_os_err rt_os_file_open(rt_os_ring* ring, const char* path, int mode, rt_os_handle* file_out);
static inline rt_os_err
rt_os_submit_pread(rt_os_ring* ring, rt_os_op* op, rt_os_handle file, uint8_t* buf, size_t len, int64_t offset, uint64_t user_data);
static inline rt_os_err
rt_os_submit_pwrite(rt_os_ring* ring, rt_os_op* op, rt_os_handle file, const uint8_t* buf, size_t len, int64_t offset, uint64_t user_data);
static inline rt_os_err rt_os_submit_fsync(rt_os_ring* ring, rt_os_op* op, rt_os_handle file, uint64_t user_data);

static inline rt_os_err rt_os_file_size(rt_os_handle file, int64_t* size_out);
static inline rt_os_err rt_os_file_truncate(rt_os_handle file, int64_t size);
static inline rt_os_err rt_os_dir_sync(const char* path);
static inline rt_os_err rt_os_file_unlink(const char* path);
static inline rt_os_err rt_os_file_rename(const char* from_path, const char* to_path);
static inline rt_os_err rt_os_file_replace(const char* path, const uint8_t* buf, size_t len);
static inline rt_os_err rt_os_dir_create(const char* path);
static inline rt_os_err rt_os_dir_lock(rt_os_ring* ring, const char* path, rt_os_handle* lock_out);
static inline rt_os_err
rt_os_dir_list(const char* path, void* ctx, int (*emit_entry)(void* ctx, const char* name, size_t len));
static inline rt_os_err rt_os_file_mtime_ms(const char* path, int64_t* mtime_ms_out);

/* Async-signal-safe diagnostic output for stats, alloc_report, debug_heap, and profiler snapshots (no slot table lock). */
static inline int64_t   rt_os_stderr_write(const void* buf, size_t len);
static inline rt_os_err
rt_os_diag_atomic_write(const char* final_path, const char* tmp_path, int (*write_fn)(intptr_t raw_h, void* ctx), void* ctx);
static inline int64_t   rt_os_diag_chunk(intptr_t raw_h, const void* buf, size_t len);

/* ---- 6. Timers and clocks ---- */

static inline uint64_t  rt_os_monotonic_ns(void);
static inline int64_t   rt_os_wall_ms(void);
static inline uint64_t  rt_os_wall_ns(void);
static inline void      rt_os_cpu_ns(uint64_t* user_ns_out, uint64_t* sys_ns_out);
static inline rt_os_err
rt_os_timer_submit(rt_os_ring* ring, rt_os_op* op, rt_os_deadline_ns deadline_ns, uint64_t user_data);
static inline rt_os_err rt_os_timer_cancel(rt_os_ring* ring, rt_os_op* op);

/* ---- 7. CPU features, CRC-32C, hardware counters, process stack, and signals ---- */

static inline int      rt_os_cpu_has_crc32c(void);

enum {
    RT_OS_CTR_INSTR = 0, RT_OS_CTR_CYCLES = 1, RT_OS_CTR_BRANCH_MISS = 2,
    RT_OS_CTR_CACHE_MISS = 3, RT_OS_CTR_CACHE_REF = 4, RT_OS_CTR_N = 5
};
enum { RT_OS_CTRS_BASIC = 0, RT_OS_CTRS_FULL = 1, RT_OS_CTRS_NOHW = 2 };
enum { RT_OS_CTR_SRC_HW = 0, RT_OS_CTR_SRC_NONE = 1, RT_OS_CTR_SRC_CALLGRIND = 2 };

static inline int      rt_os_counters_open(int set);
static inline void     rt_os_counters_start(void);
static inline void     rt_os_counters_stop(uint64_t out[RT_OS_CTR_N]);
static inline void     rt_os_counters_close(void);

typedef void (*rt_os_sig_fn)(int);
static inline int            rt_os_run_on_stack(size_t stack_bytes, void (*fn)(void*), void* arg);
static inline void           rt_os_on_term(rt_os_sig_fn handler);
static inline void           rt_os_on_usr1(rt_os_sig_fn handler);
static inline void           rt_os_ignore_broken_pipe(void);
static inline _Noreturn void rt_os_exit_now(int code);
static inline void           rt_os_arm_exit_guard(unsigned ms, rt_os_sig_fn on_fire);
static inline int            rt_os_sample_start(uint32_t hz, rt_os_sig_fn h);
static inline void           rt_os_sample_stop(void);

#ifdef RT_PROFILER
typedef void (*rt_os_ctx_fn)(void* ctx);
static inline int      rt_os_prof_start(uint32_t hz, rt_os_ctx_fn h);
static inline void     rt_os_prof_stop(void);
static inline int      rt_os_wall_start(uint32_t hz, rt_os_ctx_fn h);
static inline void     rt_os_wall_stop(void);
static inline uint64_t rt_os_ctx_pc(void* ctx);
static inline int      rt_os_ctx_walk(void* ctx, uint64_t* out, int max);
static inline int      rt_os_here_walk(uint64_t* out, int max);
#endif

#endif /* CAIMAN_RUNTIME_OS_H */
