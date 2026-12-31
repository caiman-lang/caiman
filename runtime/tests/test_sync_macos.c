/* Area os/macos/io: rt_os_sync and rt_os_dir_sync (B-2127, decision 118.68). The two system calls (fcntl, fsync) go through
   the macros RT_OS_SYNC_FCNTL and RT_OS_SYNC_FSYNC, defined below as recorders that forward to the real call or fail with a
   forced errno. macOS only: run.sh builds this file in the Darwin set (-DRT_OS_MACOS) and nowhere else. */
#include <errno.h>
#include <fcntl.h>
#include <unistd.h>
#include <stdlib.h>
#include <string.h>
#include <stdio.h>
#ifndef RT_OS_MACOS
#error "test_sync_macos.c is built with -DRT_OS_MACOS only (runtime/tests/run.sh, Darwin set)"
#endif

typedef struct { int kind; int cmd; int fd; } t_call; /* kind: 0 fcntl, 1 fsync */
static t_call t_calls[16];
static int t_ncalls = 0;
static int t_force_barrier = 0, t_force_full = 0, t_force_fsync = 0; /* errno to return with -1; 0 forwards the real call */
static int t_fcntl_rec(int fd, int cmd, int arg) {
    int f = cmd == F_BARRIERFSYNC ? t_force_barrier : cmd == F_FULLFSYNC ? t_force_full : 0;
    if (t_ncalls < 16) t_calls[t_ncalls] = (t_call){0, cmd, fd};
    t_ncalls++;
    if (f) { errno = f; return -1; }
    return fcntl(fd, cmd, arg);
}
static int t_fsync_rec(int fd) {
    if (t_ncalls < 16) t_calls[t_ncalls] = (t_call){1, 0, fd};
    t_ncalls++;
    if (t_force_fsync) { errno = t_force_fsync; return -1; }
    return fsync(fd);
}
#define RT_OS_SYNC_FCNTL t_fcntl_rec
#define RT_OS_SYNC_FSYNC t_fsync_rec
#include "harness.h"

static char dir[] = "/tmp/rt_syncm_XXXXXX";
static int fd_new(const char* name) {
    char p[300];
    snprintf(p, sizeof p, "%s/%s", dir, name);
    int fd = open(p, O_RDWR | O_CREAT | O_TRUNC, 0644);
    CHECK(fd >= 0);
    CHECK_EQ((int)write(fd, "x", 1), 1);
    return fd;
}
static void reset(void) { t_ncalls = 0; t_force_barrier = t_force_full = t_force_fsync = 0; errno = 0; }

static void default_mode_makes_one_barrier(void) {
    int fd = fd_new("a");
    reset();
    rt_os_sync_mode_cache = -1;
    unsetenv("CAIMAN_SYNC");
    CHECK_EQ(rt_os_sync(fd), 0);
    CHECK_EQ(t_ncalls, 1);
    CHECK(t_calls[0].kind == 0 && t_calls[0].cmd == F_BARRIERFSYNC && t_calls[0].fd == fd);
    close(fd);
}
static void dir_sync_makes_one_full_flush_on_a_directory_fd(void) {
    reset();
    CHECK_EQ(rt_os_dir_sync(dir), 0);
    CHECK_EQ(t_ncalls, 1);
    CHECK(t_calls[0].kind == 0 && t_calls[0].cmd == F_FULLFSYNC);
    CHECK_EQ(t_calls[0].fd >= 0, 1);
}
static void unsupported_barrier_falls_to_full_then_fsync(void) {
    int errs[3] = {ENOTSUP, EINVAL, ENOTTY}, i;
    int fd = fd_new("c");
    for (i = 0; i < 3; i++) {
        reset();
        t_force_barrier = errs[i];
        CHECK_EQ(rt_os_sync(fd), 0);
        CHECK_EQ(t_ncalls, 2);
        CHECK(t_calls[0].cmd == F_BARRIERFSYNC && t_calls[1].kind == 0 && t_calls[1].cmd == F_FULLFSYNC);
        reset();
        t_force_barrier = errs[i];
        t_force_full = errs[i];
        CHECK_EQ(rt_os_sync(fd), 0);
        CHECK_EQ(t_ncalls, 3);
        CHECK(t_calls[0].cmd == F_BARRIERFSYNC && t_calls[1].cmd == F_FULLFSYNC && t_calls[2].kind == 1);
        reset(); /* the directory: full, then fsync */
        t_force_full = errs[i];
        CHECK_EQ(rt_os_dir_sync(dir), 0);
        CHECK_EQ(t_ncalls, 2);
        CHECK(t_calls[0].cmd == F_FULLFSYNC && t_calls[1].kind == 1);
    }
    close(fd);
}
static void another_error_returns_at_once_with_its_errno(void) {
    int fd = fd_new("d");
    reset();
    t_force_barrier = EIO;
    CHECK_EQ(rt_os_sync(fd), 1);
    CHECK_EQ(t_ncalls, 1);
    CHECK_EQ(errno, EIO);
    reset();
    t_force_barrier = ENOTSUP;
    t_force_full = EIO;
    CHECK_EQ(rt_os_sync(fd), 1);
    CHECK_EQ(t_ncalls, 2);
    CHECK_EQ(errno, EIO);
    reset();
    t_force_full = EIO;
    CHECK_EQ(rt_os_dir_sync(dir), 1);
    CHECK_EQ(t_ncalls, 1);
    CHECK_EQ(errno, EIO);
    reset();
    t_force_barrier = ENOTSUP;
    t_force_full = ENOTSUP;
    t_force_fsync = EIO;
    CHECK_EQ(rt_os_sync(fd), 1);
    CHECK_EQ(t_ncalls, 3);
    CHECK_EQ(errno, EIO);
    close(fd);
}
/* The mode is cached per process: each value runs in a forked child. Exit code: 10 + first command (1 barrier, 2 full) when it
   made exactly one call; 99 otherwise. */
static int child_cmd(const char* val) {
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (pid == 0) {
        int fd = fd_new("e");
        reset();
        if (val) setenv("CAIMAN_SYNC", val, 1); else unsetenv("CAIMAN_SYNC");
        rt_os_sync_mode_cache = -1;
        if (rt_os_sync(fd) != 0 || t_ncalls != 1 || t_calls[0].kind != 0) _exit(99);
        _exit(t_calls[0].cmd == F_BARRIERFSYNC ? 11 : t_calls[0].cmd == F_FULLFSYNC ? 12 : 99);
    }
    int st = 0;
    CHECK(waitpid(pid, &st, 0) == pid);
    CHECK(WIFEXITED(st));
    return WEXITSTATUS(st);
}
static void the_environment_variable_picks_the_mode(void) {
    CHECK_EQ(child_cmd("full"), 12);
    CHECK_EQ(child_cmd("barrier"), 11);
    CHECK_EQ(child_cmd(""), 11);
    CHECK_EQ(child_cmd(NULL), 11);
    CHECK_EQ(child_cmd("fulll"), 12); /* a typo falls on the safe side */
    CHECK_EQ(child_cmd("Barrier"), 12);
}
static void real_calls_succeed_on_a_file_and_a_directory(void) {
    int fd = fd_new("f");
    reset();
    rt_os_sync_mode_cache = -1;
    unsetenv("CAIMAN_SYNC");
    CHECK_EQ(rt_os_sync(fd), 0);
    CHECK_EQ(rt_os_dir_sync(dir), 0);
    CHECK_EQ(rt_os_sync_chain(fd, 0), 0);
    close(fd);
    CHECK_EQ(rt_os_dir_sync("/nonexistent_dir_for_sync_test"), 1);
}

int main(void) {
    CHECK(mkdtemp(dir) != NULL);
    RUN(the_environment_variable_picks_the_mode);
    RUN(default_mode_makes_one_barrier);
    RUN(dir_sync_makes_one_full_flush_on_a_directory_fd);
    RUN(unsupported_barrier_falls_to_full_then_fsync);
    RUN(another_error_returns_at_once_with_its_errno);
    RUN(real_calls_succeed_on_a_file_and_a_directory);
    { char cmd[400]; snprintf(cmd, sizeof cmd, "rm -rf %s", dir); if (system(cmd) != 0) { /* leave it */ } }
    T_DONE();
}
