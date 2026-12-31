/* std/dns/cm_dns.c: POSIX getaddrinfo & RFC 1035 UDP/TCP wire resolver for Stage-F3 blocking pool (B-2409, B-2444). */
#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif
#ifdef __APPLE__
#ifndef _DARWIN_C_SOURCE
#define _DARWIN_C_SOURCE
#endif
#endif

#include <arpa/inet.h>
#include <ctype.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <netdb.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <time.h>
#include <unistd.h>

enum {
    DNS_ST_OK = 0,
    DNS_ST_MALFORMED = -1,
    DNS_ST_NXDOMAIN = -2,
    DNS_ST_SERVFAIL = -3,
    DNS_ST_TIMEOUT = -4,
    DNS_ST_BUF_SMALL = -5,
    DNS_ST_IO = -9,
    DNS_ST_NO_NAMESERVER = -10
};

#define DNS_MAX_SERVERS 8
#define DNS_MAX_ADDRS 64

typedef struct {
    struct sockaddr_storage addr;
    socklen_t len;
} DnsServer;

static inline __attribute__((unused)) void cm_dns_wr_be32(uint8_t* p, uint32_t v) {
    p[0] = (uint8_t)((v >> 24) & 0xFFu);
    p[1] = (uint8_t)((v >> 16) & 0xFFu);
    p[2] = (uint8_t)((v >> 8) & 0xFFu);
    p[3] = (uint8_t)(v & 0xFFu);
}

static inline __attribute__((unused)) int64_t cm_dns_now_ms(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) return 0;
    return (int64_t)ts.tv_sec * 1000LL + (int64_t)(ts.tv_nsec / 1000000L);
}

static inline __attribute__((unused)) int cm_dns_set_nonblock(int fd) {
    int fl = fcntl(fd, F_GETFL, 0);
    if (fl < 0) return -1;
    return fcntl(fd, F_SETFL, fl | O_NONBLOCK);
}

static inline __attribute__((unused)) int cm_dns_write_out(uint8_t* buf, size_t cap, const uint8_t* data, size_t len) {
    if (4u + len > cap) {
        if (cap >= 4u) cm_dns_wr_be32(buf, (uint32_t)len);
        return DNS_ST_BUF_SMALL;
    }
    cm_dns_wr_be32(buf, (uint32_t)len);
    if (len > 0 && data) memcpy(buf + 4, data, len);
    return DNS_ST_OK;
}

static inline __attribute__((unused)) int cm_dns_list_contains(char list[][INET6_ADDRSTRLEN], int count, const char* s) {
    for (int i = 0; i < count; i++) {
        if (strcmp(list[i], s) == 0) return 1;
    }
    return 0;
}

static inline __attribute__((unused)) int cm_dns_parse_server_token(const char* tok, DnsServer* out) {
    char host[128];
    int port = 53;
    memset(out, 0, sizeof *out);
    if (!tok || tok[0] == '\0') return 0;

    if (tok[0] == '[') {
        const char* rb = strchr(tok, ']');
        if (!rb) return 0;
        size_t hlen = (size_t)(rb - (tok + 1));
        if (hlen == 0 || hlen >= sizeof host) return 0;
        memcpy(host, tok + 1, hlen);
        host[hlen] = '\0';
        if (rb[1] == ':') {
            char* ep = NULL;
            long p = strtol(rb + 2, &ep, 10);
            if (!ep || *ep != '\0' || p < 1 || p > 65535) return 0;
            port = (int)p;
        } else if (rb[1] != '\0') {
            return 0;
        }
    } else {
        const char* first_c = strchr(tok, ':');
        const char* last_c = strrchr(tok, ':');
        if (first_c && first_c == last_c) {
            size_t hlen = (size_t)(first_c - tok);
            if (hlen == 0 || hlen >= sizeof host) return 0;
            memcpy(host, tok, hlen);
            host[hlen] = '\0';
            char* ep = NULL;
            long p = strtol(first_c + 1, &ep, 10);
            if (!ep || *ep != '\0' || p < 1 || p > 65535) return 0;
            port = (int)p;
        } else {
            size_t hlen = strlen(tok);
            if (hlen == 0 || hlen >= sizeof host) return 0;
            memcpy(host, tok, hlen + 1);
        }
    }

    struct sockaddr_in sa4;
    memset(&sa4, 0, sizeof sa4);
    if (inet_pton(AF_INET, host, &sa4.sin_addr) == 1) {
        sa4.sin_family = AF_INET;
        sa4.sin_port = htons((uint16_t)port);
        memcpy(&out->addr, &sa4, sizeof sa4);
        out->len = (socklen_t)sizeof sa4;
        return 1;
    }
    struct sockaddr_in6 sa6;
    memset(&sa6, 0, sizeof sa6);
    if (inet_pton(AF_INET6, host, &sa6.sin6_addr) == 1) {
        sa6.sin6_family = AF_INET6;
        sa6.sin6_port = htons((uint16_t)port);
        memcpy(&out->addr, &sa6, sizeof sa6);
        out->len = (socklen_t)sizeof sa6;
        return 1;
    }
    return 0;
}

static inline __attribute__((unused)) int cm_dns_parse_resolv_file(const char* path, DnsServer* list, int cur, int cap) {
    FILE* fp = fopen(path, "r");
    if (!fp) return cur;
    char line[512];
    while (cur < cap && fgets(line, (int)sizeof line, fp) != NULL) {
        char* p = line;
        while (*p == ' ' || *p == '\t') p++;
        if (*p == '#' || *p == ';' || *p == '\0' || *p == '\n' || *p == '\r') continue;
        if (strncmp(p, "nameserver", 10) != 0) continue;
        p += 10;
        if (*p != ' ' && *p != '\t') continue;
        while (*p == ' ' || *p == '\t') p++;
        char* end = p;
        while (*end != '\0' && *end != ' ' && *end != '\t' && *end != '\r' && *end != '\n' && *end != '#' && *end != ';') {
            end++;
        }
        *end = '\0';
        char* pct = strchr(p, '%');
        if (pct) *pct = '\0';
        if (cm_dns_parse_server_token(p, &list[cur])) {
            cur++;
        }
    }
    fclose(fp);
    return cur;
}

static inline __attribute__((unused)) int cm_dns_load_servers(DnsServer* list, int cap) {
    const char* env = getenv("CAIMAN_DNS_SERVERS");
    if (env != NULL) {
        int n = 0;
        const char* p = env;
        while (*p != '\0' && n < cap) {
            while (*p == ',' || *p == ' ' || *p == '\t' || *p == ';') p++;
            if (*p == '\0') break;
            const char* start = p;
            while (*p != '\0' && *p != ',' && *p != ' ' && *p != '\t' && *p != ';') p++;
            size_t tlen = (size_t)(p - start);
            if (tlen > 0 && tlen < 160) {
                char tok[160];
                memcpy(tok, start, tlen);
                tok[tlen] = '\0';
                if (cm_dns_parse_server_token(tok, &list[n])) n++;
            }
        }
        return n;
    }

    const char* rc_path = getenv("CAIMAN_DNS_RESOLV_CONF");
    if (rc_path != NULL && rc_path[0] != '\0') {
        return cm_dns_parse_resolv_file(rc_path, list, 0, cap);
    }

    int n = cm_dns_parse_resolv_file("/etc/resolv.conf", list, 0, cap);
#ifdef __APPLE__
    if (n == 0) {
        n = cm_dns_parse_resolv_file("/var/run/resolv.conf", list, n, cap);
    }
    if (n == 0) {
        DIR* dir = opendir("/etc/resolver");
        if (dir) {
            struct dirent* de = NULL;
            while (n < cap && (de = readdir(dir)) != NULL) {
                if (de->d_name[0] == '.') continue;
                char pbuf[512];
                int w = snprintf(pbuf, sizeof pbuf, "/etc/resolver/%s", de->d_name);
                if (w > 0 && (size_t)w < sizeof pbuf) {
                    n = cm_dns_parse_resolv_file(pbuf, list, n, cap);
                }
            }
            closedir(dir);
        }
    }
#endif
    return n;
}

static inline __attribute__((unused)) int cm_dns_same_peer(const struct sockaddr_storage* a, const struct sockaddr_storage* b) {
    if (a->ss_family != b->ss_family) return 0;
    if (a->ss_family == AF_INET) {
        struct sockaddr_in sa, sb;
        memcpy(&sa, a, sizeof sa);
        memcpy(&sb, b, sizeof sb);
        return sa.sin_port == sb.sin_port && sa.sin_addr.s_addr == sb.sin_addr.s_addr;
    }
    if (a->ss_family == AF_INET6) {
        struct sockaddr_in6 sa, sb;
        memcpy(&sa, a, sizeof sa);
        memcpy(&sb, b, sizeof sb);
        return sa.sin6_port == sb.sin6_port && memcmp(&sa.sin6_addr, &sb.sin6_addr, 16) == 0;
    }
    return 0;
}

static inline __attribute__((unused)) int cm_dns_poll_wait(int fd, short events, int64_t deadline_ms) {
    for (;;) {
        int64_t left = deadline_ms - cm_dns_now_ms();
        if (left <= 0) return 0;
        int wait = left > 30000 ? 30000 : (int)left;
        struct pollfd pfd;
        pfd.fd = fd;
        pfd.events = events;
        pfd.revents = 0;
        int pr = poll(&pfd, 1, wait);
        if (pr < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        if (pr == 0) return 0;
        if (pfd.revents & (POLLERR | POLLNVAL)) return -1;
        return 1;
    }
}

static inline __attribute__((unused)) int cm_dns_tcp_write_all(int fd, const uint8_t* p, size_t n, int64_t deadline_ms) {
    size_t off = 0;
    while (off < n) {
        ssize_t w = send(fd, p + off, n - off, 0);
        if (w > 0) {
            off += (size_t)w;
            continue;
        }
        if (w < 0 && errno == EINTR) continue;
        if (w < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) {
            int pr = cm_dns_poll_wait(fd, POLLOUT, deadline_ms);
            if (pr <= 0) return pr == 0 ? DNS_ST_TIMEOUT : DNS_ST_IO;
            continue;
        }
        return DNS_ST_IO;
    }
    return DNS_ST_OK;
}

static inline __attribute__((unused)) int cm_dns_tcp_read_exact(int fd, uint8_t* p, size_t n, int64_t deadline_ms) {
    size_t off = 0;
    while (off < n) {
        ssize_t r = recv(fd, p + off, n - off, 0);
        if (r > 0) {
            off += (size_t)r;
            continue;
        }
        if (r == 0) return DNS_ST_IO;
        if (errno == EINTR) continue;
        if (errno == EAGAIN || errno == EWOULDBLOCK) {
            int pr = cm_dns_poll_wait(fd, POLLIN, deadline_ms);
            if (pr <= 0) return pr == 0 ? DNS_ST_TIMEOUT : DNS_ST_IO;
            continue;
        }
        return DNS_ST_IO;
    }
    return DNS_ST_OK;
}

static inline __attribute__((unused)) int cm_dns_tcp_query(
    const DnsServer* srv,
    const uint8_t* q,
    size_t qlen,
    int64_t timeout_ms,
    uint8_t* out_buf,
    size_t cap
) {
    if (qlen > 65535u) return DNS_ST_MALFORMED;
    int fd = socket(srv->addr.ss_family, SOCK_STREAM, 0);
    if (fd < 0) return DNS_ST_IO;
    if (cm_dns_set_nonblock(fd) != 0) {
        close(fd);
        return DNS_ST_IO;
    }
    int64_t deadline = cm_dns_now_ms() + (timeout_ms < 250 ? 250 : timeout_ms);
    int cr = connect(fd, (const struct sockaddr*)&srv->addr, srv->len);
    if (cr < 0) {
        if (errno != EINPROGRESS) {
            close(fd);
            return DNS_ST_IO;
        }
        int pr = cm_dns_poll_wait(fd, POLLOUT, deadline);
        if (pr <= 0) {
            close(fd);
            return pr == 0 ? DNS_ST_TIMEOUT : DNS_ST_IO;
        }
        int soerr = 0;
        socklen_t solen = (socklen_t)sizeof soerr;
        if (getsockopt(fd, SOL_SOCKET, SO_ERROR, &soerr, &solen) != 0 || soerr != 0) {
            close(fd);
            return DNS_ST_IO;
        }
    }

    uint8_t len2[2];
    len2[0] = (uint8_t)((qlen >> 8) & 0xFFu);
    len2[1] = (uint8_t)(qlen & 0xFFu);
    int wr = cm_dns_tcp_write_all(fd, len2, 2u, deadline);
    if (wr == DNS_ST_OK) wr = cm_dns_tcp_write_all(fd, q, qlen, deadline);
    if (wr != DNS_ST_OK) {
        close(fd);
        return wr;
    }

    uint8_t rlen2[2];
    int rr = cm_dns_tcp_read_exact(fd, rlen2, 2u, deadline);
    if (rr != DNS_ST_OK) {
        close(fd);
        return rr;
    }
    size_t rlen = ((size_t)rlen2[0] << 8) | (size_t)rlen2[1];
    if (rlen < 12u) {
        close(fd);
        return DNS_ST_MALFORMED;
    }
    uint8_t* rbuf = (uint8_t*)malloc(rlen);
    if (!rbuf) {
        close(fd);
        return DNS_ST_IO;
    }
    rr = cm_dns_tcp_read_exact(fd, rbuf, rlen, deadline);
    close(fd);
    if (rr != DNS_ST_OK) {
        free(rbuf);
        return rr;
    }
    if (rbuf[0] != q[0] || rbuf[1] != q[1]) {
        free(rbuf);
        return DNS_ST_MALFORMED;
    }
    int rc = cm_dns_write_out(out_buf, cap, rbuf, rlen);
    free(rbuf);
    return rc;
}

static inline __attribute__((unused)) int cm_dns_bind_ephemeral(int fd, int family) {
    if (family == AF_INET) {
        struct sockaddr_in b4;
        memset(&b4, 0, sizeof b4);
        b4.sin_family = AF_INET;
        b4.sin_addr.s_addr = htonl(INADDR_ANY);
        b4.sin_port = 0;
        return bind(fd, (const struct sockaddr*)&b4, (socklen_t)sizeof b4);
    }
    if (family == AF_INET6) {
        struct sockaddr_in6 b6;
        memset(&b6, 0, sizeof b6);
        b6.sin6_family = AF_INET6;
        b6.sin6_addr = in6addr_any;
        b6.sin6_port = 0;
        return bind(fd, (const struct sockaddr*)&b6, (socklen_t)sizeof b6);
    }
    return -1;
}

int64_t cm_dns_has_override(void) {
    const char* env = getenv("CAIMAN_DNS_SERVERS");
    return (env != NULL) ? 1 : 0;
}

int32_t cm_dns_getaddrinfo(
    int64_t req_len,
    int64_t port,
    int64_t family_pref,
    uint8_t* buf,
    size_t cap
) {
    if (!buf || req_len <= 0 || req_len >= 256 || (size_t)req_len > cap || cap < 8u) {
        return DNS_ST_MALFORMED;
    }
    char host[256];
    for (int64_t i = 0; i < req_len; i++) {
        if (buf[i] == 0) return DNS_ST_MALFORMED;
        host[i] = (char)buf[i];
    }
    host[req_len] = '\0';

    char port_str[16];
    const char* serv = NULL;
    if (port > 0 && port <= 65535) {
        snprintf(port_str, sizeof port_str, "%lld", (long long)port);
        serv = port_str;
    }

    struct addrinfo hints;
    memset(&hints, 0, sizeof hints);
    hints.ai_socktype = SOCK_STREAM;
    if (family_pref == 4) hints.ai_family = AF_INET;
    else if (family_pref == 6) hints.ai_family = AF_INET6;
    else hints.ai_family = AF_UNSPEC;

    struct addrinfo* res = NULL;
    int rc = getaddrinfo(host, serv, &hints, &res);
    if (rc != 0) {
        if (rc == EAI_NONAME
#ifdef EAI_NODATA
            || rc == EAI_NODATA
#endif
        ) {
            return DNS_ST_NXDOMAIN;
        }
        if (rc == EAI_AGAIN) return DNS_ST_SERVFAIL;
        return DNS_ST_IO;
    }

    char v6[DNS_MAX_ADDRS][INET6_ADDRSTRLEN];
    char v4[DNS_MAX_ADDRS][INET6_ADDRSTRLEN];
    int n6 = 0;
    int n4 = 0;
    for (struct addrinfo* cur = res; cur != NULL; cur = cur->ai_next) {
        char ip[INET6_ADDRSTRLEN];
        if (cur->ai_family == AF_INET6 && n6 < DNS_MAX_ADDRS) {
            struct sockaddr_in6 s6;
            memcpy(&s6, cur->ai_addr, sizeof s6);
            if (inet_ntop(AF_INET6, &s6.sin6_addr, ip, sizeof ip) && !cm_dns_list_contains(v6, n6, ip)) {
                memcpy(v6[n6], ip, strlen(ip) + 1);
                n6++;
            }
        } else if (cur->ai_family == AF_INET && n4 < DNS_MAX_ADDRS) {
            struct sockaddr_in s4;
            memcpy(&s4, cur->ai_addr, sizeof s4);
            if (inet_ntop(AF_INET, &s4.sin_addr, ip, sizeof ip) && !cm_dns_list_contains(v4, n4, ip)) {
                memcpy(v4[n4], ip, strlen(ip) + 1);
                n4++;
            }
        }
    }
    freeaddrinfo(res);

    size_t out_len = 0;
    uint8_t out_tmp[4096];
    int max_n = n6 > n4 ? n6 : n4;
    for (int i = 0; i < max_n; i++) {
        const char* pair[2];
        int pn = 0;
        if (i < n6) pair[pn++] = v6[i];
        if (i < n4) pair[pn++] = v4[i];
        for (int k = 0; k < pn; k++) {
            size_t slen = strlen(pair[k]);
            size_t need = (out_len > 0 ? 1u : 0u) + slen;
            if (out_len + need > sizeof out_tmp) break;
            if (out_len > 0) out_tmp[out_len++] = (uint8_t)'\n';
            memcpy(out_tmp + out_len, pair[k], slen);
            out_len += slen;
        }
    }
    return cm_dns_write_out(buf, cap, out_tmp, out_len);
}

int32_t cm_dns_wire_query(
    int64_t req_len,
    int64_t attempt_ms,
    int64_t max_attempts,
    uint8_t* buf,
    size_t cap
) {
    if (!buf || req_len < 12 || req_len > 4096 || (size_t)req_len > cap || cap < 16u) {
        return DNS_ST_MALFORMED;
    }
    uint8_t qcopy[4096];
    memcpy(qcopy, buf, (size_t)req_len);

    DnsServer servers[DNS_MAX_SERVERS];
    int n_srv = cm_dns_load_servers(servers, DNS_MAX_SERVERS);
    if (n_srv <= 0) {
        return DNS_ST_NO_NAMESERVER;
    }

    int64_t per_ms = attempt_ms <= 0 ? 500 : (attempt_ms > 30000 ? 30000 : attempt_ms);
    int attempts = max_attempts <= 0 ? 2 : (max_attempts > 6 ? 6 : (int)max_attempts);

    uint8_t rx[4096];
    for (int att = 0; att < attempts; att++) {
        const DnsServer* srv = &servers[att % n_srv];
        int fd = socket(srv->addr.ss_family, SOCK_DGRAM, 0);
        if (fd < 0) continue;
        if (cm_dns_set_nonblock(fd) != 0 || cm_dns_bind_ephemeral(fd, srv->addr.ss_family) != 0) {
            close(fd);
            continue;
        }
        ssize_t sent = sendto(fd, qcopy, (size_t)req_len, 0, (const struct sockaddr*)&srv->addr, srv->len);
        if (sent != (ssize_t)req_len) {
            close(fd);
            continue;
        }
        int64_t deadline = cm_dns_now_ms() + per_ms;
        for (;;) {
            int pr = cm_dns_poll_wait(fd, POLLIN, deadline);
            if (pr <= 0) break;
            struct sockaddr_storage from;
            socklen_t flen = (socklen_t)sizeof from;
            memset(&from, 0, sizeof from);
            ssize_t r = recvfrom(fd, rx, sizeof rx, 0, (struct sockaddr*)&from, &flen);
            if (r < 0) {
                if (errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK) continue;
                break;
            }
            if (r < 12) continue;
            if (!cm_dns_same_peer(&from, &srv->addr)) continue;
            if (rx[0] != qcopy[0] || rx[1] != qcopy[1]) continue;
            if ((rx[2] & 0x80u) == 0) continue;
            close(fd);
            if ((rx[2] & 0x02u) != 0) {
                int64_t tcp_ms = per_ms * 2;
                if (tcp_ms < 500) tcp_ms = 500;
                return cm_dns_tcp_query(srv, qcopy, (size_t)req_len, tcp_ms, buf, cap);
            }
            return cm_dns_write_out(buf, cap, rx, (size_t)r);
        }
        close(fd);
    }
    return DNS_ST_TIMEOUT;
}
