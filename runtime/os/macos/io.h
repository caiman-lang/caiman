// area: os/macos/io: files, sockets, read and write instead of zero-copy send (POSIX.1-2008 plus Darwin)
// Part of the embedded C runtime (runtime/os/macos/index.h lists the order). Lines starting with // are not embedded.
#include <sys/file.h>
#include <sys/uio.h>
#include <limits.h>
#ifndef RT_LISTEN_BACKLOG
#define RT_LISTEN_BACKLOG 4096
#endif
typedef struct iovec rt_os_iov;
#ifdef IOV_MAX
#define RT_OS_IOV_MAX IOV_MAX
#else
#define RT_OS_IOV_MAX 1024
#endif
static inline void rt_os_iov_set(rt_os_iov* v, const void* p, size_t n) { v->iov_base = (void*)(uintptr_t)p; v->iov_len = n; }
static inline int64_t rt_os_sock_sendv(int fd, const rt_os_iov* iov, int n) { return (int64_t)writev(fd, iov, n); }
static inline int64_t rt_os_file_writev(int fd, const rt_os_iov* iov, int n) { return (int64_t)writev(fd, iov, n); }
enum { RT_OS_OPEN_APPEND = 0, RT_OS_OPEN_CREATE = 1, RT_OS_OPEN_READ = 2, RT_OS_OPEN_WRITE_TRUNC = 3, RT_OS_OPEN_CREATE_PRIVATE = 4 };
/* System calls an operation makes besides the one its caller counts (sys_other in the stats; lane 209): an open sets
   close-on-exec in the same call (O_CLOEXEC); accept is followed by the three fcntl calls of rt_os_fd_nonblock and setsockopt; a
   listener is socket, setsockopt, bind, listen and three fcntl calls; a client socket is socket and three fcntl calls. */
enum { RT_OS_OPEN_EXTRA = 0, RT_OS_ACCEPT_EXTRA = 4, RT_OS_LISTEN_CALLS = 7, RT_OS_SOCKET_CALLS = 4 };
/* No zero-copy send: rt_os_sendfile always reports RT_OS_E_NOTSUP without a system call, and rt_tcp_sendfile reads the
   file and sends the bytes. */
#define RT_OS_SENDFILE_ZC 0
/* Close-on-exec is set by the open itself (O_CLOEXEC, POSIX.1-2008, in Darwin since 10.7), as on Linux. */
static inline int rt_os_open(const char* path, int mode) {
    switch (mode) {
    case RT_OS_OPEN_APPEND: return open(path, O_RDWR | O_CREAT | O_APPEND | O_CLOEXEC, 0644);
    case RT_OS_OPEN_CREATE: return open(path, O_RDWR | O_CREAT | O_TRUNC | O_APPEND | O_CLOEXEC, 0644);
    case RT_OS_OPEN_READ: return open(path, O_RDONLY | O_CLOEXEC);
    default: {
        int fl = (mode == RT_OS_OPEN_CREATE_PRIVATE)
            ? (O_RDWR | O_CREAT | O_TRUNC | O_APPEND | O_CLOEXEC | O_NOFOLLOW)
            : (O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC);
        return open(path, fl, mode == RT_OS_OPEN_CREATE_PRIVATE ? 0600 : 0644);
    }
    }
}
static inline void rt_os_close(int fd) { close(fd); }
static inline void rt_os_fd_nonblock(int fd) {
    int fl = fcntl(fd, F_GETFL, 0);
    if (fl >= 0) fcntl(fd, F_SETFL, fl | O_NONBLOCK);
    fcntl(fd, F_SETFD, FD_CLOEXEC);
}
static inline int rt_os_fd_read_only(int fd) {
    int fl = fcntl(fd, F_GETFL);
    return fl >= 0 && (fl & O_ACCMODE) == O_RDONLY;
}
static inline int64_t rt_os_write(int fd, const void* p, size_t n) { return (int64_t)write(fd, p, n); }
static inline int64_t rt_os_pread(int fd, void* p, size_t n, int64_t pos) { return (int64_t)pread(fd, p, n, (off_t)pos); }
/* Durability on macOS (B-2127, decision 118.68). fsync on Darwin only hands the data to the drive; it does not flush the drive's
   cache, and F_FULLFSYNC (which does) costs about 3 ms. So rt_os_sync issues F_BARRIERFSYNC: an ordering barrier (syncs persist in
   order; it does not wait for the drive). rt_os_dir_sync issues F_FULLFSYNC, which drains the device cache: every earlier
   barrier-synced write on that device and the directory entry are then on stable storage. After a power cut, a returned dir_sync,
   file_rename or file_replace survives with every earlier file_sync; file_syncs after the last full flush may be lost, only as a
   suffix. CAIMAN_SYNC (read once, at the first sync): unset, empty or "barrier" is the barrier above; "full" or any other value
   (a typo falls on the safe side) makes rt_os_sync use F_FULLFSYNC too, as Linux's guarantee. Fallback, on ENOTSUP, EINVAL or
   ENOTTY only (a file system without the command): barrier, then F_FULLFSYNC, then fsync. Any other error returns 1 at once, no
   retry, errno as the failing call set it (docs/design/FAILURE_MODEL.md row 11a). The two calls go through macros a test overrides. */
#ifndef RT_OS_SYNC_FCNTL
#define RT_OS_SYNC_FCNTL fcntl
#endif
#ifndef RT_OS_SYNC_FSYNC
#define RT_OS_SYNC_FSYNC fsync
#endif
static int rt_os_sync_mode_cache = -1; /* -1 not read yet, 0 barrier, 1 full; one program thread syncs, the main thread never does */
static inline int rt_os_sync_full_mode(void) {
    if (rt_os_sync_mode_cache < 0) {
        const char* v = getenv("CAIMAN_SYNC");
        rt_os_sync_mode_cache = (v == NULL || v[0] == 0 || strcmp(v, "barrier") == 0) ? 0 : 1;
    }
    return rt_os_sync_mode_cache;
}
static inline int rt_os_sync_unsupported(int e) { return e == ENOTSUP || e == EINVAL || e == ENOTTY; }
/* The chain: barrier (when asked) -> F_FULLFSYNC -> fsync. One call when the first succeeds. 0 or 1. */
static inline int rt_os_sync_chain(int fd, int barrier) {
    if (barrier) {
        if (RT_OS_SYNC_FCNTL(fd, F_BARRIERFSYNC, 0) == 0) return 0;
        if (!rt_os_sync_unsupported(errno)) return 1;
    }
    if (RT_OS_SYNC_FCNTL(fd, F_FULLFSYNC, 0) == 0) return 0;
    if (!rt_os_sync_unsupported(errno)) return 1;
    return RT_OS_SYNC_FSYNC(fd) == 0 ? 0 : 1;
}
static inline int rt_os_sync(int fd) { return rt_os_sync_chain(fd, !rt_os_sync_full_mode()); }
static inline int rt_os_file_size(int fd, int64_t* out) {
    struct stat st;
    if (fstat(fd, &st) != 0) return 1;
    *out = (int64_t)st.st_size;
    return 0;
}
static inline int rt_os_truncate(int fd, int64_t size) { return ftruncate(fd, (off_t)size) == 0 ? 0 : 1; }
static inline int rt_os_rename(const char* from, const char* to) { return rename(from, to) == 0 ? 0 : 1; }
/* Directories, names and metadata (lane 074). One attempt per call; a failure returns 1 (or -1 from rt_os_dir_next) and
   leaves errno as the failing call set it. */
static inline void rt_os_clear_err(void) { errno = 0; }
/* One directory level, mode 0755. 0 when it was made or already is a directory; else 1 with the errno of mkdir. */
static inline int rt_os_mkdir(const char* path) {
    struct stat st;
    int e;
    if (mkdir(path, 0755) == 0) return 0;
    e = errno;
    if (e == EEXIST && stat(path, &st) == 0 && S_ISDIR(st.st_mode)) return 0;
    errno = e;
    return 1;
}
/* A parent level of a path: as rt_os_mkdir, but a file in the way is ENOTDIR (the path below it cannot exist), not EEXIST. */
static inline int rt_os_mkdir_parent(const char* path) {
    if (rt_os_mkdir(path) == 0) return 0;
    if (errno == EEXIST) errno = ENOTDIR;
    return 1;
}
/* Opens the directory read-only (O_DIRECTORY | O_CLOEXEC), flushes it with F_FULLFSYNC (B-2127, 118.68: the full flush that makes
   every earlier barrier-synced write durable), closes it. 0 or 1. */
static inline int rt_os_dir_sync(const char* path) {
    int fd = open(path, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    int r, e;
    if (fd < 0) return 1;
    r = rt_os_sync_chain(fd, 0);
    e = errno;
    close(fd);
    errno = e;
    return r;
}
/* An exclusive, non-blocking lock on a directory (lane 075): as the Linux file (O_CLOEXEC in the open).
   flock is not in POSIX.1-2008 but is on Linux, the BSDs and macOS; a port without it fails the build here. */
enum { RT_OS_DIR_LOCK_EXTRA = 1 };
static inline int rt_os_dir_lock(const char* path) {
    int fd = open(path, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    int e;
    if (fd < 0) return -1;
    if (flock(fd, LOCK_EX | LOCK_NB) != 0) {
        e = errno;
        close(fd);
        errno = e;
        return -1;
    }
    return fd;
}
/* unlink(2). A file that does not exist is done (0). */
static inline int rt_os_unlink(const char* path) {
    if (unlink(path) == 0 || errno == ENOENT) return 0;
    if (errno == EPERM) {
        struct stat st;
        int e = errno;
        if (lstat(path, &st) == 0 && S_ISDIR(st.st_mode)) errno = EISDIR;
        else errno = e;
    }
    return 1;
}
/* opendir(3): the directory stream, or NULL (errno set). */
static inline void* rt_os_dir_open(const char* path) {
    return opendir(path);
}
/* The next entry (its name is valid until the next call): 1 with *name, 0 at the end, -1 on a failure (errno set). */
static inline int rt_os_dir_next(void* d, const char** name) {
    struct dirent* e;
    errno = 0;
    e = readdir((DIR*)d);
    if (e == NULL) return errno == 0 ? 0 : -1;
    *name = e->d_name;
    return 1;
}
/* closedir(3). errno is kept, so a caller can close on its failure path. */
static inline void rt_os_dir_close(void* d) {
    int e = errno;
    closedir((DIR*)d);
    errno = e;
}
/* stat(2): the modification time in milliseconds since the epoch (sec * 1000 + nsec / 1000000). 0 or 1. */
static inline int rt_os_mtime_ms(const char* path, int64_t* out) {
    struct stat st;
    if (stat(path, &st) != 0) return 1;
    return rt_os_timespec_to_ms((int64_t)st.st_mtimespec.tv_sec, (int64_t)st.st_mtimespec.tv_nsec, out);
}
static inline int64_t rt_os_sock_read(int fd, void* p, size_t n) { return (int64_t)read(fd, p, n); }
/* write(2) on a socket: a closed peer raises SIGPIPE unless the process ignores it (rt_os_ignore_broken_pipe). */
static inline int64_t rt_os_sock_send(int fd, const void* p, size_t n) { return (int64_t)write(fd, p, n); }
/* 127.0.0.1 as a network-order address. */
static inline uint32_t rt_os_ip4_loopback(void) { return htonl(INADDR_LOOPBACK); }
/* 1 when a read on `fd` would not wait: data, end of input, an error, a regular file (poll reports those at once), or a
   descriptor open for writing only (the read fails at once, EBADF). 0 when it would wait. Never changes the descriptor's
   flags (stdin is shared with the parent shell). */
static inline int rt_os_fd_ready(int fd) {
    struct pollfd p;
    int r;
    p.fd = fd;
    p.events = POLLIN;
    p.revents = 0;
    do r = poll(&p, 1, 0); while (r < 0 && errno == EINTR);
    if (r == 0) {
        int fl = fcntl(fd, F_GETFL); /* poll(POLLIN) on the write end of a pipe never reports */
        if (fl >= 0 && (fl & O_ACCMODE) == O_WRONLY) return 1;
    }
    return r != 0;
}
/* Dotted-quad IPv4 text (four decimal parts, nothing else: no name, no IPv6, no port) to a network-order address.
   0 when it parses, else 1. `z` is NUL-terminated. */
static inline int rt_os_ip4_parse(const char* z, uint32_t* addr_be) {
    struct in_addr in;
    if (inet_pton(AF_INET, z, &in) != 1) return 1;
    *addr_be = in.s_addr;
    return 0;
}
static inline int rt_os_tcp_listen_at(uint32_t addr_be, int64_t port) {
    int fd;
    int one = 1;
    struct sockaddr_in a;
    fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) return -1;
    setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    memset(&a, 0, sizeof a);
    a.sin_family = AF_INET;
    a.sin_port = htons((uint16_t)port);
    a.sin_addr.s_addr = addr_be;
    if (bind(fd, (struct sockaddr*)&a, sizeof a) != 0 || listen(fd, RT_LISTEN_BACKLOG) != 0) {
        int e = errno;
        close(fd);
        errno = e;
        return -1;
    }
    rt_os_fd_nonblock(fd);
    return fd;
}
static inline int rt_os_tcp_listen(int64_t port) {
    int fd;
    int one = 1;
    struct sockaddr_in a;
    fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) return -1;
    setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    memset(&a, 0, sizeof a);
    a.sin_family = AF_INET;
    a.sin_port = htons((uint16_t)port);
    a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    if (bind(fd, (struct sockaddr*)&a, sizeof a) != 0 || listen(fd, RT_LISTEN_BACKLOG) != 0) {
        int e = errno;
        close(fd);
        errno = e;
        return -1;
    }
    rt_os_fd_nonblock(fd);
    return fd;
}
/* accept then the flags in separate calls (there is no accept4 in the standard). */
static inline int rt_os_tcp_accept(int lfd) {
    int c = accept(lfd, NULL, NULL);
    if (c >= 0) {
        int one = 1;
        rt_os_fd_nonblock(c);
        setsockopt(c, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one);
    }
    return c;
}
static inline int rt_os_tcp_socket(void) {
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) return -1;
    rt_os_fd_nonblock(fd);
    return fd;
}
static inline int rt_os_tcp_connect_at(int fd, uint32_t addr_be, int64_t port) {
    struct sockaddr_in a;
    memset(&a, 0, sizeof a);
    a.sin_family = AF_INET;
    a.sin_port = htons((uint16_t)port);
    a.sin_addr.s_addr = addr_be;
    if (connect(fd, (struct sockaddr*)&a, sizeof a) == 0) return 0;
    {
        int k = rt_os_err();
        return (k == RT_OS_E_INPROGRESS || k == RT_OS_E_INTR) ? 1 : 2;
    }
}
static inline int rt_os_tcp_connect(int fd, int64_t port) {
    return rt_os_tcp_connect_at(fd, rt_os_ip4_loopback(), port);
}
static inline int rt_os_tcp_connect_error(int fd) {
    int err = 0;
    socklen_t el = sizeof err;
    if (getsockopt(fd, SOL_SOCKET, SO_ERROR, &err, &el) != 0) return 1;
    if (err != 0) { errno = err; return 1; }
    return 0;
}
static inline int rt_os_sock_peer_ip4(int fd, int64_t* out) {
    struct sockaddr_in a;
    socklen_t n = sizeof a;
    memset(&a, 0, sizeof a);
    if (getpeername(fd, (struct sockaddr*)&a, &n) != 0) return 1;
    if (a.sin_family != AF_INET) {
        errno = EAFNOSUPPORT;
        return 1;
    }
    *out = (int64_t)ntohl(a.sin_addr.s_addr);
    return 0;
}
static inline int rt_os_sock_port(int fd, int64_t* out) {
    struct sockaddr_in a;
    socklen_t n = sizeof a;
    memset(&a, 0, sizeof a);
    if (getsockname(fd, (struct sockaddr*)&a, &n) != 0) return 1;
    if (a.sin_family != AF_INET) {
        errno = EAFNOSUPPORT;
        return 1;
    }
    *out = (int64_t)ntohs(a.sin_port);
    return 0;
}
static inline int64_t rt_os_sendfile(int sock, int ffd, int64_t off, size_t n) {
    (void)sock;
    (void)ffd;
    (void)off;
    (void)n;
    errno = ENOSYS;
    return -1;
}
