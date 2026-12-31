// area: file/sendfile: arguments, conversions, files, close, exit
// Part of the embedded C runtime (runtime/rt.h lists the order). Lines starting with // are not embedded.
/* ---- Host I/O (DECISIONS.md 25.4): real files and sockets, all descriptors non-blocking. Every host call returns
   0 (done), 1 (failed: the program gets Err(IoError)) or 2 (the riverflow suspended on a descriptor; the call is
   retried when it is ready). A wait is not traced, and the scheduler's wait (rt_poll_fds) is the only place the process sleeps. */
static int rt_argc = 0;
static char** rt_argv = NULL;

// core: id=runtime.rt_file.rt_arg cost=On alloc=no syscalls=0 hot=none tune=none
static inline rt_str rt_arg(int64_t i) {
    rt_str s;
    s.p = "";
    s.n = 0;
    s.h = NULL;
    if (i >= 0 && i + 1 < (int64_t)rt_argc) {
        s.p = rt_argv[i + 1];
        s.n = strlen(rt_argv[i + 1]);
    }
    return s;
}

/* Text as a NUL-terminated string (rt_alloc: the caller frees it with rt_free_block, else it lives until exit). */
// core: id=runtime.rt_file.rt_cstr cost=alloc alloc=yes syscalls=0 hot=none tune=none
static inline char* rt_cstr(rt_str s) {
#ifdef RT_ALLOC_PROFILE
    RT_ZONE(RT_Z_FILE);
#endif
    char* z = (char*)rt_alloc(s.n + 1);
    if (s.n > 0) memcpy(z, s.p, s.n);
    z[s.n] = 0;
    return z;
}

// core: id=runtime.rt_file.rt_fd_nonblock cost=syscall alloc=no syscalls=2 hot=none tune=rt_os_fd_nonblock: up to three fcntl calls
static inline void rt_fd_nonblock(int fd) {
    rt_os_fd_nonblock(fd);
}

/* The riverflow waits until `fd` is ready; the scheduler runs another one meanwhile (returns 2, the suspend code). */
// core: id=runtime.rt_file.rt_suspend_fd cost=On alloc=bounded syscalls=0 hot=cg-produce,cg-fetch tune=paged descriptor table + 4-ary deadline heap + persistent reactor registration
static inline int rt_suspend_fd(int64_t fd, int write) {
    int me = rt_cur;
    rt_task* t = rt_tasks[me];
    rt_fdent* ent;
    t->status = ST_WFD;
    t->wait_arg = (int)fd;
    t->wait_write = write;
    t->fd_ready = 0;
    t->poll_only = 0;
    t->timed_out = 0;
    if (t->dl_ms_next > 0) {
        uint64_t add_ns = (uint64_t)t->dl_ms_next * 1000000ull, dl;
        t->wait_deadline_ns = __builtin_add_overflow(rt_dl_clock_ns(), add_ns, &dl) ? UINT64_MAX : (dl == 0 ? 1 : dl);
        t->dl_ms_next = 0;
        rt_ndl++;
        rt_dl_heap_push(me);
    }
    rt_nwfd++;
    ent = rt_fd_at((int)fd);
    if (ent != NULL) {
        ent->task = (int32_t)(me + 1);
        if (rt_ep_on()) {
            unsigned char want = write ? 2 : 1;
            if (ent->ep_mode != want) {
                RT_SYS(RT_SYS_OTHER);
                if (rt_os_rx_set(rt_ep_fd, (int)fd, write, ent->ep_mode != 0) != 0) {
                    /* Persistent reactor refused this descriptor (e.g. EPERM on regular file): count, trace, degrade to poll(2). */
                    rt_rx_fd_refused++;
                    if (rt_tracing()) fprintf(stderr, "trace: reactor: fd %d refused by persistent set, falling back to poll\n", (int)fd);
                    t->poll_only = 1;
                    rt_npollonly++;
                } else ent->ep_mode = want;
            }
        }
    } else {
        t->poll_only = 1;
        rt_npollonly++;
    }
    rt_dispatch(me);
    return 2;
}

/* Suspends the current riverflow awaiting an in-flight io_uring send CQE on `slot` (B-2429). Flushes batched SQEs
   when the submission ring reaches RT_OS_URING_FLUSH_THRESH. */
// core: id=runtime.rt_file.rt_suspend_uring cost=On alloc=bounded syscalls=0 hot=none tune=suspends riverflow on in-flight io_uring send slot without epoll_ctl
static inline int rt_suspend_uring(int fd, int slot) {
    int me = rt_cur;
    rt_task* t = rt_tasks[me];
    t->status = ST_WFD;
    t->wait_arg = fd;
    t->wait_write = 1;
    t->fd_ready = 0;
    t->poll_only = 0;
    t->timed_out = 0;
    t->uring_slot = slot;
    t->uring_dl_ns = 0;
    if (t->dl_ms_next > 0) {
        uint64_t add_ns = (uint64_t)t->dl_ms_next * 1000000ull, dl;
        t->wait_deadline_ns = __builtin_add_overflow(rt_dl_clock_ns(), add_ns, &dl) ? UINT64_MAX : (dl == 0 ? 1 : dl);
        t->uring_dl_ns = t->wait_deadline_ns;
        t->dl_ms_next = 0;
        rt_ndl++;
        rt_dl_heap_push(me);
    }
    rt_nwfd++;
    if (rt_os_uring_pending_count() >= RT_OS_URING_FLUSH_THRESH) rt_uring_flush();
    rt_dispatch(me);
    return 2;
}

/* A path with an embedded NUL byte is refused by every path call before any system call (lane 074, lane 370): the C library would
   stop at the first NUL and use a shorter path than the program holds. */
// core: id=runtime.rt_file.rt_path_has_nul cost=On alloc=no syscalls=0 hot=none tune=none
static inline int rt_path_has_nul(rt_str path) {
    return path.n > 0 && memchr(path.p, 0, path.n) != NULL;
}

/* file_open and file_open_append: creates a missing file, keeps the contents of one that exists (R-IO-1). */
// core: id=runtime.rt_file.rt_file_open cost=syscall alloc=bounded syscalls=1 hot=none tune=none
static inline int rt_file_open(rt_str path, int64_t* out) {
    char* cp;
    int fd, e;
    if (rt_path_has_nul(path)) {
        rt_os_clear_err();
        return 1;
    }
    /* Append mode: every write is an append (file_append is the only write), so the position is the kernel's. */
    cp = rt_cstr(path);
    fd = rt_os_open(cp, RT_OS_OPEN_APPEND);
    e = errno;
    rt_free_block(cp);
    errno = e;
    RT_SYS(RT_SYS_OPEN);
    if (fd < 0) return 1;
    RT_SYS_ADD(RT_SYS_OTHER, RT_OS_OPEN_EXTRA);
    {
        int64_t h = rt_h_make(fd);
        if (h < 0) { rt_os_close(fd); RT_OS_SET_STALE(); return 1; }
        *out = h;
    }
    return 0;
}

/* file_create: creates the file, or empties an existing one (R-IO-1). */
// core: id=runtime.rt_file.rt_file_create cost=syscall alloc=bounded syscalls=1 hot=none tune=none
static inline int rt_file_create(rt_str path, int64_t* out) {
    char* cp;
    int fd, e;
    if (rt_path_has_nul(path)) {
        rt_os_clear_err();
        return 1;
    }
    cp = rt_cstr(path);
    fd = rt_os_open(cp, RT_OS_OPEN_CREATE);
    e = errno;
    rt_free_block(cp);
    errno = e;
    RT_SYS(RT_SYS_OPEN);
    if (fd < 0) return 1;
    RT_SYS_ADD(RT_SYS_OTHER, RT_OS_OPEN_EXTRA);
    {
        int64_t h = rt_h_make(fd);
        if (h < 0) { rt_os_close(fd); RT_OS_SET_STALE(); return 1; }
        *out = h;
    }
    return 0;
}

/* file_open_read: opens read-only and fails when the file does not exist (R-IO-1). */
// core: id=runtime.rt_file.rt_file_open_read cost=syscall alloc=bounded syscalls=1 hot=none tune=none
static inline int rt_file_open_read(rt_str path, int64_t* out) {
    char* cp;
    int fd, e;
    if (rt_path_has_nul(path)) {
        rt_os_clear_err();
        return 1;
    }
    cp = rt_cstr(path);
    fd = rt_os_open(cp, RT_OS_OPEN_READ);
    e = errno;
    rt_free_block(cp);
    errno = e;
    RT_SYS(RT_SYS_OPEN);
    if (fd < 0) return 1;
    RT_SYS_ADD(RT_SYS_OTHER, RT_OS_OPEN_EXTRA);
    {
        int64_t h = rt_h_make(fd);
        if (h < 0) { rt_os_close(fd); RT_OS_SET_STALE(); return 1; }
        *out = h;
    }
    return 0;
}

/* parse_int (R-CNV-1): 0 with the value, or 1 Range, 2 Format, 3 Short. Mirrors parse_int_value in interp.rs. */
// core: id=runtime.rt_file.rt_parse_int cost=On alloc=no syscalls=0 hot=none tune=none
static inline int rt_parse_int(rt_str s, int64_t* out) {
    size_t i = 0, j;
    int neg = 0, over = 0;
    uint64_t acc = 0, limit;
    if (s.n == 0) return 3;
    if (s.p[0] == '-' || s.p[0] == '+') {
        neg = s.p[0] == '-';
        i = 1;
    }
    if (i == s.n) return 2;
    for (j = i; j < s.n; j++) {
        if (s.p[j] < '0' || s.p[j] > '9') return 2;
    }
    limit = neg ? UINT64_C(9223372036854775808) : UINT64_C(9223372036854775807);
    for (j = i; j < s.n; j++) {
        if (!over) {
            if (__builtin_mul_overflow(acc, (uint64_t)10, &acc) || __builtin_add_overflow(acc, (uint64_t)(s.p[j] - '0'), &acc) || acc > limit) over = 1;
        }
    }
    if (over) return 1;
    *out = neg ? (int64_t)((uint64_t)0 - acc) : (int64_t)acc;
    return 0;
}

/* int_str (R-CNV-2): the decimal digits of n, with a leading minus when negative. */
// core: id=runtime.rt_file.rt_int_str cost=alloc alloc=yes syscalls=0 hot=none tune=none
static inline rt_str rt_int_str(int64_t n) {
    char buf[24];
    int len = snprintf(buf, sizeof buf, "%lld", (long long)n);
    char* p;
    rt_str r = rt_str_new((size_t)len, &p);
    memcpy(p, buf, (size_t)len);
    return r;
}

/* True when fd was opened read-only (file_open_read): every write on it fails (R-IO-1). */
// core: id=runtime.rt_file.rt_fd_read_only cost=syscall alloc=no syscalls=1 hot=none tune=none
static inline int rt_fd_read_only(int64_t fd) {
    RT_SYS(RT_SYS_OTHER);
    return rt_os_fd_read_only((int)fd);
}

/* Appends at the end of the file; returns the count written, all of n. The file was opened in append mode
   (rt_file_open, rt_file_create), so the write appends and no position is read first (no lseek). A file opened
   read-only refuses a write with EBADF, which is the read-only guard (R-IO-1); an empty append still checks the
   flag, since it writes nothing. */
// core: id=runtime.rt_file.rt_file_append cost=syscall alloc=no syscalls=1 hot=none tune=a loop over partial writes; one rt_os_write in the common case
static inline int rt_file_append(int64_t h, rt_bytes b, int64_t off, int64_t n, int64_t* out) {
    int64_t done = 0;
    int fd = rt_h_fd(h);
    rt_bytes_chk(b, off, n);
    if (fd < 0) { RT_OS_SET_STALE(); return 1; } /* a closed handle (lane 487): Failed, before any system call */
    if (n == 0 && rt_fd_read_only(fd)) return 1;
    while (done < n) {
        int64_t w = rt_os_write(fd, b.p + off + done, (size_t)(n - done));
        RT_SYS(RT_SYS_WRITE);
        if (w < 0) {
            if (rt_os_err() == RT_OS_E_INTR) continue;
            return 1;
        }
        done += w;
    }
    rt_stat_copy((uint64_t)n);
    *out = n;
    return 0;
}

/* Vectored file append (B-2426): batches up to RT_OS_IOV_MAX non-empty slices per writev(2), advancing across partial
   writes without heap allocation. Checks read-only on empty writes and refuses stale handles before any syscall. */
#define RT_WRITEV_BATCH (RT_OS_IOV_MAX < 1024 ? RT_OS_IOV_MAX : 1024)
// core: id=runtime.rt_file.rt_file_writev cost=syscall alloc=no syscalls=1 hot=none tune=one writev(2) per batch of up to RT_OS_IOV_MAX parts; zero heap allocation
static inline int rt_file_writev(int64_t h, const rt_bytes* parts, int nparts, int64_t* out) {
    int fd = rt_h_fd(h);
    int i, idx = 0;
    int64_t off = 0, total = 0, done = 0;
    rt_os_iov iov[RT_WRITEV_BATCH];
    if (fd < 0) { RT_OS_SET_STALE(); return 1; }
    if (nparts < 0 || (nparts > 0 && parts == NULL)) { rt_os_clear_err(); return 1; }
    for (i = 0; i < nparts; i++) {
        if (parts[i].n < 0 || (parts[i].n > 0 && parts[i].p == NULL)) { rt_os_clear_err(); return 1; }
        if (__builtin_add_overflow(total, parts[i].n, &total)) { rt_os_clear_err(); return 1; }
    }
    if (total == 0) {
        if (rt_fd_read_only(fd)) return 1;
        *out = 0;
        return 0;
    }
    while (idx < nparts) {
        int niov = 0, k;
        int64_t w;
        while (idx < nparts && off >= parts[idx].n) {
            idx++;
            off = 0;
        }
        if (idx >= nparts) break;
        rt_os_iov_set(&iov[niov++], parts[idx].p + off, (size_t)(parts[idx].n - off));
        for (k = idx + 1; k < nparts && niov < RT_WRITEV_BATCH; k++) {
            if (parts[k].n > 0) rt_os_iov_set(&iov[niov++], parts[k].p, (size_t)parts[k].n);
        }
        w = rt_os_file_writev(fd, iov, niov);
        RT_SYS(RT_SYS_WRITE);
        if (w < 0) {
            if (rt_os_err() == RT_OS_E_INTR) continue;
            return 1;
        }
        if (w == 0) return 1;
        done += w;
        {
            int64_t rem = w;
            while (rem > 0 && idx < nparts) {
                int64_t avail = parts[idx].n - off;
                if (avail <= 0) {
                    idx++;
                    off = 0;
                    continue;
                }
                if (rem < avail) {
                    off += rem;
                    rem = 0;
                } else {
                    rem -= avail;
                    idx++;
                    off = 0;
                }
            }
        }
    }
    rt_stat_copy((uint64_t)done);
    *out = done;
    return 0;
}

/* The read fills [off, off + r) of the buffer, r the count read: the filled length becomes max(len, off + r). An
   error leaves the length unchanged (R-BYT-1, DESIGN 002 C). */
// core: id=runtime.rt_file.rt_file_read_at cost=syscall alloc=no syscalls=1 hot=none tune=one rt_os_pread
static inline int rt_file_read_at(int64_t h, int64_t pos, rt_bytes* b, int64_t off, int64_t n, int64_t* out) {
    int fd = rt_h_fd(h);
    rt_bytes_wchk(*b, off, n);
    if (fd < 0) { RT_OS_SET_STALE(); return 1; }
    if (pos < 0) return 1;
    if (n == 0) {
        *out = 0;
        return 0;
    }
    for (;;) {
        int64_t r = rt_os_pread(fd, b->p + off, (size_t)n, pos);
        RT_SYS(RT_SYS_PREAD);
        if (r >= 0) {
            rt_stat_copy((uint64_t)r);
            rt_bytes_wext(b, off, (int64_t)r);
            *out = r;
            return 0;
        }
        if (rt_os_err() != RT_OS_E_INTR) return 1;
    }
}

// core: id=runtime.rt_file.rt_file_sync cost=syscall alloc=no syscalls=1 hot=none tune=none
static inline int rt_file_sync(int64_t h) {
    int fd = rt_h_fd(h);
    if (fd < 0) { RT_OS_SET_STALE(); return 1; }
    for (;;) {
        int r;
        RT_SYS(RT_SYS_FSYNC);
        r = rt_os_sync(fd);
        if (r == 0 || rt_os_err() != RT_OS_E_INTR) return r;
    }
}

// core: id=runtime.rt_file.rt_file_size cost=syscall alloc=no syscalls=1 hot=none tune=none
static inline int rt_file_size(int64_t h, int64_t* out) {
    int fd = rt_h_fd(h);
    if (fd < 0) { RT_OS_SET_STALE(); return 1; }
    RT_SYS(RT_SYS_OTHER);
    return rt_os_file_size(fd, out);
}

// core: id=runtime.rt_file.rt_file_truncate cost=syscall alloc=no syscalls=2 hot=none tune=none
static inline int rt_file_truncate(int64_t h, int64_t size) {
    int fd = rt_h_fd(h);
    if (fd < 0) { RT_OS_SET_STALE(); return 1; }
    if (size < 0 || rt_fd_read_only(fd)) return 1;
    RT_SYS(RT_SYS_OTHER);
    return rt_os_truncate(fd, size);
}

/* Directories, names and metadata (lane 074). Each returns 0 (done) or 1 (failed; errno is the failing call's, or 0 when
   the failure has no OS cause). A path with an embedded NUL byte is refused before any call. */
/* mkdir -p: each level from the top is made (an existing directory is done); a file at the path is 1 (errno EEXIST),
   a file at a parent level is 1 (errno ENOTDIR). */
// core: id=runtime.rt_file.rt_dir_create cost=syscall alloc=bounded syscalls=2 hot=none tune=one mkdir per level of the path; stops at the first failure
static inline int rt_dir_create(rt_str path) {
    char* cp;
    size_t i;
    int r = 0, e;
    if (rt_path_has_nul(path)) {
        rt_os_clear_err();
        return 1;
    }
    cp = rt_cstr(path);
    for (i = 1; i < path.n && r == 0; i++) {
        if (cp[i] != '/') continue;
        cp[i] = 0;
        RT_SYS(RT_SYS_OTHER);
        r = rt_os_mkdir_parent(cp);
        cp[i] = '/';
    }
    if (r == 0) {
        RT_SYS(RT_SYS_OTHER);
        r = rt_os_mkdir(cp);
    }
    e = errno;
    rt_free_block(cp);
    errno = e;
    return r;
}

/* fsync of a directory, so a rename or a create inside it is on stable storage (open, fsync, close). */
// core: id=runtime.rt_file.rt_dir_sync cost=syscall alloc=bounded syscalls=3 hot=none tune=none
static inline int rt_dir_sync(rt_str path) {
    char* cp;
    int r, e;
    if (rt_path_has_nul(path)) {
        rt_os_clear_err();
        return 1;
    }
    cp = rt_cstr(path);
    for (;;) {
        RT_SYS(RT_SYS_OPEN);
        RT_SYS(RT_SYS_FSYNC);
        RT_SYS(RT_SYS_CLOSE);
        r = rt_os_dir_sync(cp);
        if (r == 0 || rt_os_err() != RT_OS_E_INTR) break;
    }
    e = errno;
    rt_free_block(cp);
    errno = e;
    return r;
}

/* The directory a path names a file in (lane 075): the text before the last '/', "/" when that text is empty and there is
   a slash, "." when there is no slash. The result points into `p` or at a literal. */
// core: id=runtime.rt_file.rt_parent_of cost=On alloc=no syscalls=0 hot=none tune=none
static inline rt_str rt_parent_of(rt_str p) {
    size_t i = p.n;
    rt_str r;
    r.h = NULL;
    while (i > 0 && p.p[i - 1] != '/') i--;
    if (i == 0) {
        r.p = ".";
        r.n = 1;
    } else if (i == 1) {
        r.p = "/";
        r.n = 1;
    } else {
        r.p = p.p;
        r.n = i - 1;
    }
    return r;
}

/* dir_lock: an exclusive, non-blocking lock on a directory, held by the File it returns until that File is closed (an
   unwind closes it too) or the process dies. A second holder is 1 with errno EWOULDBLOCK (Failed); a missing directory
   is 1 with ENOENT (NotFound). */
// core: id=runtime.rt_file.rt_dir_lock cost=syscall alloc=bounded syscalls=2 hot=none tune=none
static inline int rt_dir_lock(rt_str path, int64_t* out) {
    char* cp;
    int fd, e;
    if (rt_path_has_nul(path)) {
        rt_os_clear_err();
        return 1;
    }
    cp = rt_cstr(path);
    fd = rt_os_dir_lock(cp);
    e = errno;
    rt_free_block(cp);
    errno = e;
    RT_SYS(RT_SYS_OPEN);
    if (fd < 0) return 1;
    RT_SYS_ADD(RT_SYS_OTHER, RT_OS_DIR_LOCK_EXTRA);
    {
        int64_t h = rt_h_make(fd);
        if (h < 0) { rt_os_close(fd); RT_OS_SET_STALE(); return 1; }
        *out = h;
    }
    return 0;
}

/* file_rename: renames inside one directory, replacing `to`, then syncs that directory. The two paths must have the same
   parent text, else the call fails before any system call (errno 0, cause Failed). 1 after a successful rename means the
   directory sync failed: the rename has happened. */
// core: id=runtime.rt_file.rt_file_rename cost=syscall alloc=bounded syscalls=4 hot=none tune=rename, then rt_dir_sync (open, fsync, close)
static inline int rt_file_rename(rt_str from, rt_str to) {
    rt_str pf = rt_parent_of(from);
    rt_str pt = rt_parent_of(to);
    char* cf;
    char* ct;
    int r, e;
    if (rt_path_has_nul(from) || rt_path_has_nul(to) || pf.n != pt.n || memcmp(pf.p, pt.p, pf.n) != 0) {
        rt_os_clear_err();
        return 1;
    }
    cf = rt_cstr(from);
    ct = rt_cstr(to);
    RT_SYS(RT_SYS_OTHER);
    r = rt_os_rename(cf, ct);
    e = errno;
    rt_free_block(cf);
    rt_free_block(ct);
    errno = e;
    if (r != 0) return 1;
    return rt_dir_sync(pf);
}

/* file_replace: `path` holds exactly b[off, off + n) or its old contents. Writes `<path>.tmp` (created or emptied), all n
   bytes, fdatasync, close, rename onto `path`, then a sync of the directory. A failure before the rename leaves the
   temporary file (the next replace overwrites it) and `path` untouched. The bounds are those of file_append. */
// core: id=runtime.rt_file.rt_file_replace cost=syscall alloc=bounded syscalls=8 hot=none tune=a loop over partial writes; open, write, fdatasync, close, rename, then rt_dir_sync
static inline int rt_file_replace(rt_str path, rt_bytes b, int64_t off, int64_t n) {
    char* cp;
    char* tmp;
    int fd, e = 0, bad = 0;
    int64_t done = 0;
    rt_str dir;
    rt_bytes_chk(b, off, n);
    if (rt_path_has_nul(path)) {
        rt_os_clear_err();
        return 1;
    }
    dir = rt_parent_of(path);
    cp = rt_cstr(path);
    tmp = (char*)rt_alloc(path.n + 5);
    memcpy(tmp, path.p, path.n);
    memcpy(tmp + path.n, ".tmp", 5);
    fd = rt_os_open(tmp, RT_OS_OPEN_CREATE_PRIVATE);
    RT_SYS(RT_SYS_OPEN);
    if (fd < 0) {
        e = errno;
        bad = 1;
    } else {
        RT_SYS_ADD(RT_SYS_OTHER, RT_OS_OPEN_EXTRA);
        while (done < n) {
            int64_t w = rt_os_write(fd, b.p + off + done, (size_t)(n - done));
            RT_SYS(RT_SYS_WRITE);
            if (w < 0) {
                if (rt_os_err() == RT_OS_E_INTR) continue;
                e = errno;
                bad = 1;
                break;
            }
            done += w;
        }
        if (!bad) {
            rt_stat_copy((uint64_t)n);
            for (;;) {
                RT_SYS(RT_SYS_FSYNC);
                if (rt_os_sync(fd) == 0) break;
                if (rt_os_err() != RT_OS_E_INTR) {
                    e = errno;
                    bad = 1;
                    break;
                }
            }
        }
        RT_SYS(RT_SYS_CLOSE);
        rt_os_close(fd);
        if (!bad) {
            RT_SYS(RT_SYS_OTHER);
            if (rt_os_rename(tmp, cp) != 0) {
                e = errno;
                bad = 1;
            }
        }
    }
    rt_free_block(tmp);
    rt_free_block(cp);
    errno = e;
    if (bad) return 1;
    return rt_dir_sync(dir);
}

/* Removes a file. A missing file is done (0); a directory is 1 (EISDIR or EPERM). */
// core: id=runtime.rt_file.rt_file_unlink cost=syscall alloc=bounded syscalls=1 hot=none tune=none
static inline int rt_file_unlink(rt_str path) {
    char* cp;
    int r, e;
    if (rt_path_has_nul(path)) {
        rt_os_clear_err();
        return 1;
    }
    cp = rt_cstr(path);
    RT_SYS(RT_SYS_OTHER);
    r = rt_os_unlink(cp);
    e = errno;
    rt_free_block(cp);
    errno = e;
    return r;
}

/* The modification time of a file, in milliseconds since the epoch (stat). */
// core: id=runtime.rt_file.rt_file_mtime cost=syscall alloc=bounded syscalls=1 hot=none tune=none
static inline int rt_file_mtime(rt_str path, int64_t* out) {
    char* cp;
    int r, e;
    if (rt_path_has_nul(path)) {
        rt_os_clear_err();
        return 1;
    }
    cp = rt_cstr(path);
    RT_SYS(RT_SYS_OTHER);
    r = rt_os_mtime_ms(cp, out);
    e = errno;
    rt_free_block(cp);
    errno = e;
    return r;
}

/* Bytewise order of two names: memcmp over the common prefix, then the shorter one first (no locale collation). */
// core: id=runtime.rt_file.rt_name_cmp cost=On alloc=no syscalls=0 hot=none tune=none
static inline int rt_name_cmp(const void* a, const void* b) {
    const rt_str* x = (const rt_str*)a;
    const rt_str* y = (const rt_str*)b;
    size_t m = x->n < y->n ? x->n : y->n;
    int c = m > 0 ? memcmp(x->p, y->p, m) : 0;
    if (c != 0) return c;
    return x->n < y->n ? -1 : (x->n > y->n ? 1 : 0);
}

/* The names held by rt_dir_list (each an rt_alloc block, the list itself too). */
// core: id=runtime.rt_file.rt_dir_names_free cost=On alloc=no syscalls=0 hot=none tune=one rt_free_block per name
static inline void rt_dir_names_free(rt_str* ents, size_t cnt) {
    size_t i;
    for (i = 0; i < cnt; i++) rt_free_block((void*)ents[i].p);
    if (ents != NULL) rt_free_block(ents);
}

/* The entries of a directory except . and .., sorted bytewise, in one new Bytes: for each name a two-byte big-endian
   length, then the name (an empty directory gives an empty buffer). 0 with *out, or 1: the directory cannot be opened or
   read (errno of the failing call), a name is longer than 65535 bytes, or the listing is above the Bytes limit (errno 0). */
// core: id=runtime.rt_file.rt_dir_list cost=alloc alloc=yes syscalls=3 hot=none tune=one open, one readdir per entry (libc batches getdents), one close; names are copied to rt_alloc blocks and sorted with qsort
static inline int rt_dir_list(rt_str path, rt_bytes* out) {
    char* cp;
    void* d;
    rt_str* ents = NULL;
    size_t cnt = 0, cap = 0, total = 0, i, off;
    const char* nm;
    rt_bytes b;
    int st = 0, r;
    if (rt_path_has_nul(path)) {
        rt_os_clear_err();
        return 1;
    }
    cp = rt_cstr(path);
    RT_SYS(RT_SYS_OPEN);
    d = rt_os_dir_open(cp);
    {
        int e = errno;
        rt_free_block(cp);
        errno = e;
    }
    if (d == NULL) return 1;
    for (;;) {
        size_t ln;
        char* z;
        RT_SYS(RT_SYS_OTHER);
        r = rt_os_dir_next(d, &nm);
        if (r == 0) break;
        if (r < 0) {
            st = 1;
            break;
        }
        if (strcmp(nm, ".") == 0 || strcmp(nm, "..") == 0) continue;
        ln = strlen(nm);
        if (ln > 65535) {
            rt_os_clear_err();
            st = 1;
            break;
        }
        if (cnt == cap) {
            size_t nc = cap > 0 ? cap * 2 : 16;
            rt_str* ne = (rt_str*)rt_alloc(nc * sizeof *ne);
            if (cnt > 0) memcpy(ne, ents, cnt * sizeof *ne);
            if (ents != NULL) rt_free_block(ents);
            ents = ne;
            cap = nc;
        }
        z = (char*)rt_alloc(ln);
        memcpy(z, nm, ln);
        ents[cnt].p = z;
        ents[cnt].n = ln;
        ents[cnt].h = NULL;
        cnt++;
        total += 2 + ln;
    }
    rt_os_dir_close(d);
    if (st == 0 && total > (size_t)RT_BYTES_MAX) {
        rt_os_clear_err();
        st = 1;
    }
    if (st != 0) {
        int e = errno;
        rt_dir_names_free(ents, cnt);
        errno = e;
        return 1;
    }
    if (cnt > 1) qsort(ents, cnt, sizeof *ents, rt_name_cmp);
    b = rt_bytes_new((int64_t)total);
    off = 0;
    for (i = 0; i < cnt; i++) {
        size_t ln = ents[i].n;
        b.p[off] = (uint8_t)(ln >> 8);
        b.p[off + 1] = (uint8_t)(ln & 0xFF);
        memcpy(b.p + off + 2, ents[i].p, ln);
        off += 2 + ln;
    }
    rt_dir_names_free(ents, cnt);
    *out = b;
    return 0;
}

/* Closes a descriptor: wakes any riverflow waiting on it in ST_WFD (B-1788), removes any persistent reactor
   registration, clears its hints, bumps its 31-bit close generation, and closes the OS descriptor. */
// core: id=runtime.rt_file.rt_fd_close cost=syscall alloc=bounded syscalls=1 hot=none tune=wakes any ST_WFD waiter on fd before close (B-1788) and bumps 31-bit generation in paged table
static inline void rt_fd_close(int fd) {
    rt_fdent* ent;
    RT_SYS(RT_SYS_CLOSE);
    ent = rt_fd_at(fd);
    if (ent != NULL) {
        if (ent->task != 0) {
            int w = (int)ent->task - 1;
            ent->task = 0;
            if (w >= 0 && w < rt_ntasks && rt_tasks[w] != &rt_dead_task &&
                rt_tasks[w]->status == ST_WFD && rt_tasks[w]->wait_arg == fd) {
                rt_tasks[w]->fd_ready = 1;
                rt_enqueue(w);
            }
        }
        if (ent->ep_mode != 0 && rt_ep_fd >= 0) {
            rt_os_rx_forget(rt_ep_fd, fd);
        }
        ent->ep_mode = 0;
        ent->short_fd = 0;
        ent->gen = (ent->gen + 1u) & 0x7fffffffu;   /* 31 bits: a handle is never negative */
    }
    rt_os_close(fd);
}

/* close and the end of a `with`: the handle's descriptor is closed once. A stale handle (closed already, or its number taken by
   another file) closes nothing: the second close of a handle must not close what the number holds now (lane 487). */
// core: id=runtime.rt_file.rt_host_close cost=syscall alloc=bounded syscalls=1 hot=none tune=the first close of a number at or above RT_MAXFD may grow rt_big_gen (rt_fd_close)
static inline void rt_host_close(int64_t h) {
    int fd = rt_h_fd(h);
    if (fd >= 0) rt_fd_close(fd);
}

/* exit(code): the trace line, then the process ends with the code (the low eight bits, as a shell shows them). */
// core: id=runtime.rt_file.rt_host_exit cost=On alloc=bounded syscalls=0 hot=none tune=none
static inline void rt_host_exit(int64_t code) {
    rt_buf m;
    memset(&m, 0, sizeof m);
    if (rt_tracing()) {
        rt_rf(&m, rt_cur);
        rt_b_str(&m, "exits with status ");
        rt_b_int(&m, code);
        rt_logbuf(&m);
    } else rt_untraced();
    rt_exit((int)code);
}

