// area: os/linux/io: files, sockets, zero-copy send
// Part of the embedded C runtime (runtime/os/linux/index.h lists the order). Lines starting with // are not embedded.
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
// core: id=runtime.io.rt_os_sock_sendv cost=syscall alloc=no syscalls=1 hot=none tune=one writev(2) over up to RT_OS_IOV_MAX slices
static inline int64_t rt_os_sock_sendv(int fd, const rt_os_iov* iov, int n) {
    return (int64_t)writev(fd, iov, n);
}
// core: id=runtime.io.rt_os_file_writev cost=syscall alloc=no syscalls=1 hot=none tune=one writev(2) over up to RT_OS_IOV_MAX slices
static inline int64_t rt_os_file_writev(int fd, const rt_os_iov* iov, int n) {
    return (int64_t)writev(fd, iov, n);
}
/* Descriptors are small ints. Every call below makes one attempt and returns -1 (or 1) on failure; rt_os_err gives the
   kind. Open modes of rt_os_open. */
enum { RT_OS_OPEN_APPEND = 0, RT_OS_OPEN_CREATE = 1, RT_OS_OPEN_READ = 2, RT_OS_OPEN_WRITE_TRUNC = 3, RT_OS_OPEN_CREATE_PRIVATE = 4 };
/* System calls an operation makes besides the one its caller counts (the stats count them as sys_other; lane 209): an
   open is one call; accept4 is followed by setsockopt(TCP_NODELAY); a listener is socket, setsockopt, bind, listen and
   the three fcntl calls of rt_os_fd_nonblock; a client socket is socket and those three fcntl calls. */
enum { RT_OS_OPEN_EXTRA = 0, RT_OS_ACCEPT_EXTRA = 1, RT_OS_LISTEN_CALLS = 7, RT_OS_SOCKET_CALLS = 4 };
/* 1 when this platform sends file bytes to a socket without a copy through user space (a call of rt_os_sendfile is
   then one system call that the stats count). */
#ifdef RT_SF_FORCE_FALLBACK
#define RT_OS_SENDFILE_ZC 0
#else
#define RT_OS_SENDFILE_ZC 1
#endif
// core: id=runtime.io.rt_os_open cost=syscall alloc=no syscalls=4 hot=none tune=none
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
/* Non-blocking and close-on-exec. */
// core: id=runtime.io.rt_os_fd_nonblock cost=syscall alloc=no syscalls=3 hot=none tune=none
static inline void rt_os_fd_nonblock(int fd) {
    int fl = fcntl(fd, F_GETFL, 0);
    if (fl >= 0) fcntl(fd, F_SETFL, fl | O_NONBLOCK);
    fcntl(fd, F_SETFD, FD_CLOEXEC);
}
/* True when fd was opened for reading only. */
// core: id=runtime.io.rt_os_fd_read_only cost=syscall alloc=no syscalls=1 hot=none tune=none
static inline int rt_os_fd_read_only(int fd) {
    int fl = fcntl(fd, F_GETFL);
    return fl >= 0 && (fl & O_ACCMODE) == O_RDONLY;
}
/* File write at the end (the file was opened with RT_OS_OPEN_APPEND or CREATE), file read at a position. */
static inline int64_t rt_os_write(int fd, const void* p, size_t n) { return (int64_t)write(fd, p, n); }
static inline int64_t rt_os_pread(int fd, void* p, size_t n, int64_t pos) { return (int64_t)pread(fd, p, n, (off_t)pos); }
/* Data (not metadata) of the file to stable storage. */
static inline int rt_os_sync(int fd) { return fdatasync(fd) == 0 ? 0 : 1; }
// core: id=runtime.io.rt_os_file_size cost=syscall alloc=no syscalls=1 hot=none tune=none
static inline int rt_os_file_size(int fd, int64_t* out) {
    struct stat st;
    if (fstat(fd, &st) != 0) return 1;
    *out = (int64_t)st.st_size;
    return 0;
}
static inline int rt_os_truncate(int fd, int64_t size) { return ftruncate(fd, (off_t)size) == 0 ? 0 : 1; }
/* Replaces `to` with `from` in one step. */
static inline int rt_os_rename(const char* from, const char* to) { return rename(from, to) == 0 ? 0 : 1; }
/* Directories, names and metadata (lane 074). One attempt per call; a failure returns 1 (or -1 from rt_os_dir_next) and
   leaves errno as the failing call set it. */
static inline void rt_os_clear_err(void) { errno = 0; }
/* One directory level, mode 0755. 0 when it was made or already is a directory; else 1 with the errno of mkdir. */
// core: id=runtime.io.rt_os_mkdir cost=syscall alloc=no syscalls=2 hot=none tune=stat only after EEXIST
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
// core: id=runtime.io.rt_os_mkdir_parent cost=syscall alloc=no syscalls=2 hot=none tune=stat only after EEXIST
static inline int rt_os_mkdir_parent(const char* path) {
    if (rt_os_mkdir(path) == 0) return 0;
    if (errno == EEXIST) errno = ENOTDIR;
    return 1;
}
/* Opens the directory read-only (O_DIRECTORY, close-on-exec), fsyncs it, closes it. 0 or 1 (errno of the failing call). */
// core: id=runtime.io.rt_os_dir_sync cost=syscall alloc=no syscalls=3 hot=none tune=none
static inline int rt_os_dir_sync(const char* path) {
    int fd = open(path, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    int r, e;
    if (fd < 0) return 1;
    r = fsync(fd);
    e = errno;
    close(fd);
    errno = e;
    return r == 0 ? 0 : 1;
}
/* An exclusive, non-blocking lock on a directory (lane 075): opens it read-only (O_DIRECTORY, close-on-exec) and takes
   flock(LOCK_EX | LOCK_NB) on the descriptor. The lock belongs to the open file description: a second open of the same
   directory, in this process or another, is refused with EWOULDBLOCK; closing the descriptor, or the death of the
   process, releases it. Returns the descriptor, or -1 with the errno of the failing call. */
enum { RT_OS_DIR_LOCK_EXTRA = 1 };
// core: id=runtime.io.rt_os_dir_lock cost=syscall alloc=no syscalls=2 hot=none tune=none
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
// core: id=runtime.io.rt_os_unlink cost=syscall alloc=no syscalls=1 hot=none tune=none
static inline int rt_os_unlink(const char* path) {
    if (unlink(path) == 0 || errno == ENOENT) return 0;
    return 1;
}
/* opendir(3): the directory stream, or NULL (errno set). */
// core: id=runtime.io.rt_os_dir_open cost=syscall alloc=no syscalls=1 hot=none tune=opendir allocates the stream (libc)
static inline void* rt_os_dir_open(const char* path) {
    return opendir(path);
}
/* The next entry (its name is valid until the next call): 1 with *name, 0 at the end, -1 on a failure (errno set). */
// core: id=runtime.io.rt_os_dir_next cost=syscall alloc=no syscalls=1 hot=none tune=readdir (libc buffers getdents)
static inline int rt_os_dir_next(void* d, const char** name) {
    struct dirent* e;
    errno = 0;
    e = readdir((DIR*)d);
    if (e == NULL) return errno == 0 ? 0 : -1;
    *name = e->d_name;
    return 1;
}
/* closedir(3). errno is kept, so a caller can close on its failure path. */
// core: id=runtime.io.rt_os_dir_close cost=syscall alloc=no syscalls=1 hot=none tune=none
static inline void rt_os_dir_close(void* d) {
    int e = errno;
    closedir((DIR*)d);
    errno = e;
}
/* stat(2): the modification time in milliseconds since the epoch (sec * 1000 + nsec / 1000000). 0 or 1. */
// core: id=runtime.io.rt_os_mtime_ms cost=syscall alloc=no syscalls=1 hot=none tune=none
static inline int rt_os_mtime_ms(const char* path, int64_t* out) {
    struct stat st;
    if (stat(path, &st) != 0) return 1;
    return rt_os_timespec_to_ms((int64_t)st.st_mtim.tv_sec, (int64_t)st.st_mtim.tv_nsec, out);
}
/* Sockets (TCP over IPv4; the tcp_listen and tcp_connect calls use 127.0.0.1). A socket call that cannot finish now fails with RT_OS_E_AGAIN. */
static inline int64_t rt_os_sock_read(int fd, void* p, size_t n) { return (int64_t)read(fd, p, n); }
/* A send to a closed peer fails; it never raises a signal (MSG_NOSIGNAL). */
static inline int64_t rt_os_sock_send(int fd, const void* p, size_t n) { return (int64_t)send(fd, p, n, MSG_NOSIGNAL); }
/* 127.0.0.1 as a network-order address. */
static inline uint32_t rt_os_ip4_loopback(void) { return htonl(INADDR_LOOPBACK); }
/* 1 when a read on `fd` would not wait: data, end of input, an error, a regular file (poll reports those at once), or a
   descriptor open for writing only (the read fails at once, EBADF). 0 when it would wait. Never changes the descriptor's
   flags (stdin is shared with the parent shell). */
// core: id=runtime.io.rt_os_fd_ready cost=syscall alloc=no syscalls=1 hot=none tune=none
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
// core: id=runtime.io.rt_os_ip4_parse cost=O1 alloc=no syscalls=0 hot=none tune=inet_pton
static inline int rt_os_ip4_parse(const char* z, uint32_t* addr_be) {
    struct in_addr in;
    if (inet_pton(AF_INET, z, &in) != 1) return 1;
    *addr_be = in.s_addr;
    return 0;
}
/* A listening socket on the IPv4 address `addr_be` (network order): reuse-address, backlog 4096, non-blocking. fd, or -1. */
// core: id=runtime.io.rt_os_tcp_listen_at cost=syscall alloc=no syscalls=8 hot=none tune=none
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
/* The same on 127.0.0.1 (tcp_listen). It keeps its own body, a copy of rt_os_tcp_listen_at with the loopback address: a
   wrapper changed the gcc -O2 code of broker/broker_std.cm (303a R3, DECISIONS 117.33). */
// core: id=runtime.io.rt_os_tcp_listen cost=syscall alloc=no syscalls=8 hot=none tune=none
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
/* The next connection: non-blocking, close-on-exec, no Nagle delay. fd, or -1 (RT_OS_E_AGAIN when none waits). */
// core: id=runtime.io.rt_os_tcp_accept cost=syscall alloc=no syscalls=2 hot=none tune=none
static inline int rt_os_tcp_accept(int lfd) {
    int c = accept4(lfd, NULL, NULL, SOCK_NONBLOCK | SOCK_CLOEXEC);
    if (c >= 0) {
        int one = 1;
        setsockopt(c, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one);
    }
    return c;
}
/* A new non-blocking socket for rt_os_tcp_connect. fd, or -1. */
// core: id=runtime.io.rt_os_tcp_socket cost=syscall alloc=no syscalls=4 hot=none tune=none
static inline int rt_os_tcp_socket(void) {
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd < 0) return -1;
    rt_os_fd_nonblock(fd);
    return fd;
}
/* Starts a connection to the IPv4 address `addr_be` (network order) and `port`. 0 connected, 1 in progress (wait until
   writable, then rt_os_tcp_connect_error), 2 failed. */
// core: id=runtime.io.rt_os_tcp_connect_at cost=syscall alloc=no syscalls=1 hot=none tune=none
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
/* The same to 127.0.0.1 (tcp_connect). */
// core: id=runtime.io.rt_os_tcp_connect cost=syscall alloc=no syscalls=1 hot=none tune=none
static inline int rt_os_tcp_connect(int fd, int64_t port) {
    return rt_os_tcp_connect_at(fd, rt_os_ip4_loopback(), port);
}
/* After the wait: 0 when the connection was made, else 1. */
// core: id=runtime.io.rt_os_tcp_connect_error cost=syscall alloc=no syscalls=1 hot=none tune=none
static inline int rt_os_tcp_connect_error(int fd) {
    int err = 0;
    socklen_t el = sizeof err;
    if (getsockopt(fd, SOL_SOCKET, SO_ERROR, &err, &el) != 0) return 1;
    if (err != 0) { errno = err; return 1; }
    return 0;
}
/* The IPv4 address of the peer of socket `fd` as a value (a.b.c.d is a*16777216 + b*65536 + c*256 + d), in *out. 0, or 1 when
   getpeername fails (errno is its) or the peer is not IPv4 (errno is EAFNOSUPPORT; the runtime opens IPv4 sockets only). */
// core: id=runtime.io.rt_os_sock_peer_ip4 cost=syscall alloc=no syscalls=1 hot=none tune=none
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
/* The local port of socket `fd` (0 to 65535), in *out. 0, or 1 when getsockname fails (errno is its) or the family is not IPv4. */
// core: id=runtime.io.rt_os_sock_port cost=syscall alloc=no syscalls=1 hot=none tune=none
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
/* Sends up to n bytes of file `ffd` from `off` to the socket without a copy through user space. Bytes sent, or -1; on a
   platform or file system that cannot do it for this pair the error kind is RT_OS_E_NOTSUP and the caller reads and
   sends instead (rt_tcp_sendfile). */
// core: id=runtime.io.rt_os_sendfile cost=syscall alloc=no syscalls=1 hot=none tune=none
static inline int64_t rt_os_sendfile(int sock, int ffd, int64_t off, size_t n) {
#ifdef RT_SF_FORCE_FALLBACK
    (void)sock; (void)ffd; (void)off; (void)n;
    errno = EINVAL;
    return -1;
#else
    off_t o = (off_t)off;
    return (int64_t)sendfile(sock, ffd, &o, n);
#endif
}
