// area: os/portable/blocking: mutex, condvar, signal-masked detached threads, non-blocking pipes for F3 pool
// Part of the optional F3 blocking runtime (not listed in os/portable/index.h). Lines starting with // are not embedded.
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdlib.h>
#include <unistd.h>

typedef struct { pthread_mutex_t m; } rt_os_mutex_t;
typedef struct { pthread_cond_t c; } rt_os_cond_t;

static inline int rt_os_mutex_init(rt_os_mutex_t* m) { return pthread_mutex_init(&m->m, NULL) == 0 ? 0 : -1; }
static inline void rt_os_mutex_destroy(rt_os_mutex_t* m) { pthread_mutex_destroy(&m->m); }
static inline void rt_os_mutex_lock(rt_os_mutex_t* m) { pthread_mutex_lock(&m->m); }
static inline void rt_os_mutex_unlock(rt_os_mutex_t* m) { pthread_mutex_unlock(&m->m); }

static inline int rt_os_cond_init(rt_os_cond_t* c) { return pthread_cond_init(&c->c, NULL) == 0 ? 0 : -1; }
static inline void rt_os_cond_destroy(rt_os_cond_t* c) { pthread_cond_destroy(&c->c); }
static inline void rt_os_cond_wait(rt_os_cond_t* c, rt_os_mutex_t* m) { pthread_cond_wait(&c->c, &m->m); }
static inline void rt_os_cond_signal(rt_os_cond_t* c) { pthread_cond_signal(&c->c); }
static inline void rt_os_cond_broadcast(rt_os_cond_t* c) { pthread_cond_broadcast(&c->c); }

typedef struct { void (*fn)(void*); void* arg; } rt_os_blk_tramp_arg;

static inline void* rt_os_blk_tramp(void* p) {
    rt_os_blk_tramp_arg a = *(rt_os_blk_tramp_arg*)p;
    free(p);
    a.fn(a.arg);
    return NULL;
}

static inline int rt_os_thread_spawn_detached(void (*fn)(void*), void* arg) {
    rt_os_blk_tramp_arg* ta = (rt_os_blk_tramp_arg*)malloc(sizeof(rt_os_blk_tramp_arg));
    pthread_attr_t at;
    pthread_t th;
    sigset_t all, old;
    int rc;
    if (ta == NULL) return -1;
    ta->fn = fn;
    ta->arg = arg;
    if (pthread_attr_init(&at) != 0) {
        free(ta);
        return -1;
    }
    if (pthread_attr_setdetachstate(&at, PTHREAD_CREATE_DETACHED) != 0) {
        pthread_attr_destroy(&at);
        free(ta);
        return -1;
    }
    sigfillset(&all);
    pthread_sigmask(SIG_SETMASK, &all, &old);
    rc = pthread_create(&th, &at, rt_os_blk_tramp, ta);
    pthread_sigmask(SIG_SETMASK, &old, NULL);
    pthread_attr_destroy(&at);
    if (rc != 0) {
        free(ta);
        return -1;
    }
    return 0;
}

static inline int rt_os_pipe_nb(int fds[2]) {
    int fl, i;
    if (pipe(fds) != 0) return -1;
    for (i = 0; i < 2; i++) {
        fl = fcntl(fds[i], F_GETFD, 0);
        if (fl < 0 || fcntl(fds[i], F_SETFD, fl | FD_CLOEXEC) != 0) goto fail;
        fl = fcntl(fds[i], F_GETFL, 0);
        if (fl < 0 || fcntl(fds[i], F_SETFL, fl | O_NONBLOCK) != 0) goto fail;
    }
    return 0;
fail:
    close(fds[0]);
    close(fds[1]);
    return -1;
}

static inline void rt_os_pipe_signal(int write_fd) {
    char b = 1;
    for (;;) {
        ssize_t w = write(write_fd, &b, 1);
        if (w == 1) break;
        if (w < 0 && errno == EINTR) continue;
        break;
    }
}

static inline void rt_os_pipe_drain(int read_fd) {
    char buf[64];
    for (;;) {
        ssize_t r = read(read_fd, buf, sizeof buf);
        if (r > 0) continue;
        if (r < 0 && errno == EINTR) continue;
        break;
    }
}
