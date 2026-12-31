/* Lane 012 step 4, local micro-experiment: server CPU per 1.1 MB Fetch-like response on loopback.
   A = pread(file -> buf) + send(buf) ; B = send(header, MSG_MORE) + sendfile(file). One connection, client thread
   on another CPU drains. Server time = CLOCK_THREAD_CPUTIME_ID of the server thread (user+system), system via getrusage.
   usage: sf_micro FILE LEN N  (FILE must be at least LEN bytes) */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/sendfile.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>
static int cfd; static long total_bytes;
static void pin(int cpu) { cpu_set_t s; CPU_ZERO(&s); CPU_SET(cpu, &s); sched_setaffinity(0, sizeof s, &s); }
static void* client(void* a) {
    pin(6); static char buf[1 << 20]; long got = 0;
    while (got < total_bytes) { ssize_t r = read(cfd, buf, sizeof buf); if (r <= 0) break; got += r; }
    return NULL;
}
static double tcpu(void) { struct timespec t; clock_gettime(CLOCK_THREAD_CPUTIME_ID, &t); return t.tv_sec * 1e6 + t.tv_nsec / 1e3; }
static double sysu(void) { struct rusage u; getrusage(RUSAGE_THREAD, &u); return u.ru_stime.tv_sec * 1e6 + u.ru_stime.tv_usec; }
int main(int argc, char** argv) {
    const char* path = argv[1]; long len = atol(argv[2]); int n = atoi(argv[3]);
    int fd = open(path, O_RDONLY); char* buf = malloc(len + 64); char hdr[64] = {0};
    pin(4);
    for (int mode = 0; mode < 2; mode++) {
        int ls = socket(AF_INET, SOCK_STREAM, 0), one = 1; struct sockaddr_in a = {0};
        setsockopt(ls, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
        a.sin_family = AF_INET; a.sin_addr.s_addr = htonl(INADDR_LOOPBACK); a.sin_port = 0;
        bind(ls, (struct sockaddr*)&a, sizeof a); listen(ls, 1); socklen_t al = sizeof a; getsockname(ls, (struct sockaddr*)&a, &al);
        cfd = socket(AF_INET, SOCK_STREAM, 0); connect(cfd, (struct sockaddr*)&a, sizeof a);
        int sfd = accept(ls, NULL, NULL); total_bytes = (long)n * (len + 64);
        pthread_t th; pthread_create(&th, NULL, client, NULL);
        double t0 = tcpu(), s0 = sysu();
        for (int i = 0; i < n; i++) {
            if (mode == 0) {
                memcpy(buf, hdr, 64);
                long got = 0; while (got < len) { ssize_t r = pread(fd, buf + 64 + got, len - got, got); if (r <= 0) return 2; got += r; }
                long sent = 0; while (sent < len + 64) { ssize_t w = send(sfd, buf + sent, len + 64 - sent, MSG_NOSIGNAL); if (w < 0) return 3; sent += w; }
            } else {
                send(sfd, hdr, 64, MSG_MORE | MSG_NOSIGNAL);
                off_t off = 0; long sent = 0; while (sent < len) { ssize_t w = sendfile(sfd, fd, &off, len - sent); if (w <= 0) return 4; sent += w; }
            }
        }
        double t1 = tcpu(), s1 = sysu();
        pthread_join(th, NULL); close(sfd); close(cfd); close(ls);
        printf("%s: %.1f us/response total, %.1f us system\n", mode ? "sendfile" : "pread+send", (t1 - t0) / n, (s1 - s0) / n);
    }
    return 0;
}
