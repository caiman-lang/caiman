/* Area net/listen backlog (B-2406): verifies invisible default RT_LISTEN_BACKLOG == 4096 across linux, macos,
   and portable, and runs a burst of non-blocking TCP connects bounded by host somaxconn with 0 ECONNREFUSED. */
#include "harness.h"
#include <dirent.h>
#include <fcntl.h>
#ifdef __APPLE__
#include <sys/sysctl.h>
#endif

static int open_fd_count(void) {
    int n = 0;
    DIR* d = opendir(T_FD_DIR);
    CHECK(d != NULL);
    while (readdir(d) != NULL) n++;
    closedir(d);
    return n;
}

static int host_somaxconn(void) {
    int v = 128;
#ifdef __APPLE__
    size_t len = sizeof v;
    if (sysctlbyname("kern.ipc.somaxconn", &v, &len, NULL, 0) != 0 || v <= 0) v = 128;
#else
    FILE* f = fopen("/proc/sys/net/core/somaxconn", "r");
    if (f != NULL) {
        if (fscanf(f, "%d", &v) != 1 || v <= 0) v = 128;
        fclose(f);
    }
#endif
    return v;
}

static void backlog_constant_is_4096(void) {
    CHECK_EQ(RT_LISTEN_BACKLOG, 4096);
}

static void burst_connects_queue_without_econnrefused(void) {
    int64_t lfd = -1, port = 0;
    int somax = host_somaxconn();
    int cap = rt_fd_cap_get();
    int max_by_cap = (cap - 64) / 2;
    int burst = somax < 1024 ? somax : 1024;
    int *cfds, i, before, accepted = 0, refused = 0;
    int64_t *sfds;
    struct sockaddr_in a;
    if (max_by_cap < burst) burst = max_by_cap;
    if (burst < 64) burst = 64;
    (void)rt_ep_on();
    before = open_fd_count();
    CHECK_EQ(rt_tcp_listen(0, &lfd), 0);
    CHECK_EQ(rt_tcp_listener_port(lfd, &port), 0);
    cfds = (int*)malloc(sizeof(int) * (size_t)burst);
    sfds = (int64_t*)malloc(sizeof(int64_t) * (size_t)burst);
    CHECK(cfds != NULL && sfds != NULL);
    memset(&a, 0, sizeof a);
    a.sin_family = AF_INET;
    a.sin_port = htons((uint16_t)port);
    a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    /* Queue all `burst` connects before accepting a single one. */
    for (i = 0; i < burst; i++) {
        int c = socket(AF_INET, SOCK_STREAM, 0);
        int r;
        CHECK(c >= 0);
        rt_fd_nonblock(c);
        r = connect(c, (struct sockaddr*)&a, sizeof a);
        if (r != 0 && errno == ECONNREFUSED) refused++;
        CHECK(r == 0 || errno == EINPROGRESS || errno == EINTR);
        cfds[i] = c;
    }
    CHECK_EQ(refused, 0);
    /* Drain all `burst` connections through rt_tcp_accept. */
    for (i = 0; i < burst; i++) {
        int spins = 0;
        sfds[i] = -1;
        while (spins < 500) {
            int r = rt_tcp_accept(lfd, &sfds[i]);
            if (r == 0) {
                accepted++;
                break;
            }
            if (r == 2) {
                spins++;
                continue;
            }
            CHECK(0);
        }
        CHECK(sfds[i] >= 0);
    }
    CHECK_EQ(accepted, burst);
    for (i = 0; i < burst; i++) {
        rt_host_close(sfds[i]);
        close(cfds[i]);
    }
    rt_host_close(lfd);
    free(cfds);
    free(sfds);
    printf("note: burst %d queued connects (somaxconn=%d): 0 ECONNREFUSED, %d accepted\n", burst, somax, accepted);
    CHECK_EQ(open_fd_count(), before);
}

int main(void) {
    t_init();
    RUN(backlog_constant_is_4096);
    RUN(burst_connects_queue_without_econnrefused);
    T_DONE();
}
