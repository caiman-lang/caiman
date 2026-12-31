/* std/uds_tls/cm_uds_tls.c: Zero-port AF_UNIX (0600 + PEERCRED) and socketpair/pipe transport
   with mandatory mutual TLS 1.3 (SSL_VERIFY_PEER | SSL_VERIFY_FAIL_IF_NO_PEER_CERT), ALPN "h2",
   and EVP_aes_256_gcm authenticated frame encryption.

   Status codes returned across the Caiman FFI boundary:
     >= 0 : success count / handle / id
     -1   : Io (syscall / bad argument / table full / missing file)
     -2   : Perms (wider than 0600 socket or 0700 parent dir, wrong owner, or symlink)
     -3   : PeerCred (LOCAL_PEERCRED / SO_PEERCRED / pipe UID mismatch)
     -4   : Verify (missing or untrusted peer certificate, hostname mismatch)
     -5   : Alpn (ALPN "h2" missing or rejected)
     -6   : Protocol (TLS handshake / record error / wrong role)
     -7   : Crypto (AES-256-GCM key, nonce, AAD, ciphertext, or tag failure)
     -8   : Closed (clean close_notify)
     -9   : Truncated (EOF without close_notify)
     -10  : WOULD_BLOCK (non-blocking retry / yield)
*/
#ifdef __linux__
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#endif

#include <openssl/ssl.h>
#include <openssl/err.h>
#include <openssl/evp.h>
#include <openssl/crypto.h>
#include <openssl/x509.h>
#include <openssl/x509v3.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/un.h>
#ifdef __APPLE__
#include <sys/ucred.h>
#endif
#include <time.h>
#include <unistd.h>

#if OPENSSL_VERSION_NUMBER < 0x10101000L
#error "std/uds_tls needs OpenSSL 1.1.1 or later"
#endif

#define CM_UDS_MAXCTX 64
#define CM_UDS_REC 16384
#define CM_UDS_MAX_GCM (16 * 1024 * 1024)
#define CM_UDS_PATH_MAX 108

#define CM_ERR_IO       (-1)
#define CM_ERR_PERMS    (-2)
#define CM_ERR_PEERCRED (-3)
#define CM_ERR_VERIFY   (-4)
#define CM_ERR_ALPN     (-5)
#define CM_ERR_PROTO    (-6)
#define CM_ERR_CRYPTO   (-7)
#define CM_ERR_CLOSED   (-8)
#define CM_ERR_TRUNC    (-9)
#define CM_ERR_AGAIN    (-10)

typedef struct {
    int fd;
    char sock_path[CM_UDS_PATH_MAX];
} cm_uds_listener;

typedef struct {
    SSL *ssl;
    int rfd;
    int wfd;
    int client;
    int ready;
    int failed;
    int alpn_rejected;
    int connecting;
    int want_dir;
    int64_t expected_uid;
    int64_t peer_uid;
} cm_uds_conn;

static SSL_CTX *cm_uds_ctx[CM_UDS_MAXCTX];
static int cm_uds_ctx_is_client[CM_UDS_MAXCTX];
static int64_t cm_uds_live_cnt = 0;
static int64_t cm_uds_last_err_val = CM_ERR_IO;

static int cm_uds_set_err(int64_t code) {
    cm_uds_last_err_val = code;
    return (int)code;
}

int64_t cm_uds_last_err(void) {
    return cm_uds_last_err_val;
}

int64_t cm_uds_live(void) {
    return cm_uds_live_cnt;
}

int64_t cm_uds_current_uid(void) {
    return (int64_t)geteuid();
}

static int cm_uds_nopass(char *buf, int size, int rwflag, void *u) {
    (void)buf; (void)size; (void)rwflag; (void)u;
    return 0;
}

static char *cm_uds_z(const char *p, size_t n) {
    char *z;
    if (!p && n > 0) return NULL;
    if (n > 0 && memchr(p, 0, n) != NULL) return NULL;
    z = (char *)malloc(n + 1);
    if (!z) return NULL;
    if (n > 0) memcpy(z, p, n);
    z[n] = '\0';
    return z;
}

static int cm_uds_set_fd_flags(int fd, int is_socket) {
    int fl = fcntl(fd, F_GETFD);
    if (fl >= 0) (void)fcntl(fd, F_SETFD, fl | FD_CLOEXEC);
    int st = fcntl(fd, F_GETFL);
    if (st < 0 || fcntl(fd, F_SETFL, st | O_NONBLOCK) < 0) return -1;
#ifdef __APPLE__
    if (is_socket) {
        int one = 1;
        (void)setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, sizeof(one));
    }
#else
    (void)is_socket;
#endif
    return 0;
}

static int cm_uds_client_hello_cb(SSL *ssl, int *al, void *arg) {
    (void)arg;
    const unsigned char *ext = NULL;
    size_t extlen = 0;
    if (SSL_client_hello_get0_ext(ssl, TLSEXT_TYPE_application_layer_protocol_negotiation, &ext, &extlen) != 1 ||
        extlen == 0) {
        cm_uds_conn *conn = (cm_uds_conn *)SSL_get_app_data(ssl);
        if (conn) conn->alpn_rejected = 1;
        *al = SSL_AD_NO_APPLICATION_PROTOCOL;
        return SSL_CLIENT_HELLO_ERROR;
    }
    return SSL_CLIENT_HELLO_SUCCESS;
}

static int cm_uds_alpn_select(SSL *ssl, const unsigned char **out, unsigned char *outlen,
                              const unsigned char *in, unsigned int inlen, void *arg) {
    (void)arg;
    cm_uds_conn *conn = (cm_uds_conn *)SSL_get_app_data(ssl);
    unsigned int i = 0;
    while (i < inlen) {
        unsigned char l = in[i];
        if (i + 1 + (unsigned int)l > inlen) break;
        if (l == 2 && memcmp(in + i + 1, "h2", 2) == 0) {
            *out = in + i + 1;
            *outlen = 2;
            return SSL_TLSEXT_ERR_OK;
        }
        i += 1 + (unsigned int)l;
    }
    if (conn) conn->alpn_rejected = 1;
    return SSL_TLSEXT_ERR_ALERT_FATAL;
}

static SSL_CTX *cm_uds_new_ctx(const SSL_METHOD *m) {
    SSL_CTX *c = SSL_CTX_new(m);
    if (!c) return NULL;
    if (SSL_CTX_set_min_proto_version(c, TLS1_3_VERSION) != 1 ||
        SSL_CTX_set_max_proto_version(c, TLS1_3_VERSION) != 1) {
        SSL_CTX_free(c);
        return NULL;
    }
    SSL_CTX_set_options(c, SSL_OP_NO_RENEGOTIATION | SSL_OP_NO_COMPRESSION | SSL_OP_NO_TICKET);
    SSL_CTX_set_mode(c, SSL_MODE_ACCEPT_MOVING_WRITE_BUFFER);
    SSL_CTX_set_session_cache_mode(c, SSL_SESS_CACHE_OFF);
    SSL_CTX_set_num_tickets(c, 0);
    SSL_CTX_set_default_passwd_cb(c, cm_uds_nopass);
    return c;
}

static int64_t cm_uds_slot(SSL_CTX *c, int client) {
    for (int i = 0; i < CM_UDS_MAXCTX; i++) {
        if (!cm_uds_ctx[i]) {
            cm_uds_ctx[i] = c;
            cm_uds_ctx_is_client[i] = client;
            return (int64_t)i;
        }
    }
    SSL_CTX_free(c);
    return CM_ERR_IO;
}

int64_t cm_uds_ctx_server(const char *cert, size_t cn, const char *key, size_t kn,
                          const char *client_ca, size_t can) {
    if (cn == 0 || kn == 0 || can == 0) return CM_ERR_IO;
    SSL_CTX *c = cm_uds_new_ctx(TLS_server_method());
    if (!c) return CM_ERR_IO;
    char *zc = cm_uds_z(cert, cn);
    char *zk = cm_uds_z(key, kn);
    char *zca = cm_uds_z(client_ca, can);
    int64_t err = 0;
    if (!zc || !zk || !zca) {
        err = CM_ERR_IO;
    } else if (SSL_CTX_use_certificate_chain_file(c, zc) != 1 ||
               SSL_CTX_use_PrivateKey_file(c, zk, SSL_FILETYPE_PEM) != 1 ||
               SSL_CTX_check_private_key(c) != 1) {
        err = CM_ERR_IO;
    } else if (SSL_CTX_load_verify_locations(c, zca, NULL) != 1) {
        err = CM_ERR_IO;
    } else {
        SSL_CTX_set_verify(c, SSL_VERIFY_PEER | SSL_VERIFY_FAIL_IF_NO_PEER_CERT, NULL);
        SSL_CTX_set_client_hello_cb(c, cm_uds_client_hello_cb, NULL);
        SSL_CTX_set_alpn_select_cb(c, cm_uds_alpn_select, NULL);
    }
    free(zc);
    free(zk);
    free(zca);
    ERR_clear_error();
    if (err != 0) {
        SSL_CTX_free(c);
        return err;
    }
    return cm_uds_slot(c, 0);
}

int64_t cm_uds_ctx_client(const char *ca, size_t can, const char *cert, size_t cn,
                          const char *key, size_t kn) {
    if (can == 0 || cn == 0 || kn == 0) return CM_ERR_IO;
    SSL_CTX *c = cm_uds_new_ctx(TLS_client_method());
    if (!c) return CM_ERR_IO;
    char *zca = cm_uds_z(ca, can);
    char *zc = cm_uds_z(cert, cn);
    char *zk = cm_uds_z(key, kn);
    int64_t err = 0;
    const unsigned char alpn[] = "\x02h2";
    if (!zca || !zc || !zk) {
        err = CM_ERR_IO;
    } else if (SSL_CTX_load_verify_locations(c, zca, NULL) != 1) {
        err = CM_ERR_IO;
    } else if (SSL_CTX_use_certificate_chain_file(c, zc) != 1 ||
               SSL_CTX_use_PrivateKey_file(c, zk, SSL_FILETYPE_PEM) != 1 ||
               SSL_CTX_check_private_key(c) != 1) {
        err = CM_ERR_IO;
    } else if (SSL_CTX_set_alpn_protos(c, alpn, sizeof(alpn) - 1) != 0) {
        err = CM_ERR_ALPN;
    } else {
        SSL_CTX_set_verify(c, SSL_VERIFY_PEER, NULL);
    }
    free(zca);
    free(zc);
    free(zk);
    ERR_clear_error();
    if (err != 0) {
        SSL_CTX_free(c);
        return err;
    }
    return cm_uds_slot(c, 1);
}

/* Verify parent directory of sock_path is a real directory (not a symlink), owned by euid, and mode <= 0700. */
static int cm_uds_check_parent_dir(const char *sock_path) {
    char parent[PATH_MAX];
    const char *slash = strrchr(sock_path, '/');
    if (!slash) {
        snprintf(parent, sizeof(parent), ".");
    } else if (slash == sock_path) {
        snprintf(parent, sizeof(parent), "/");
    } else {
        size_t plen = (size_t)(slash - sock_path);
        if (plen >= sizeof(parent)) return CM_ERR_IO;
        memcpy(parent, sock_path, plen);
        parent[plen] = '\0';
    }
    struct stat st;
    if (lstat(parent, &st) != 0) return CM_ERR_IO;
    if (S_ISLNK(st.st_mode) || !S_ISDIR(st.st_mode)) return CM_ERR_PERMS;
    if (st.st_uid != geteuid()) return CM_ERR_PERMS;
    if ((st.st_mode & 0077) != 0) return CM_ERR_PERMS;
    return 0;
}

static int cm_uds_check_sock_perms(const char *sock_path) {
    struct stat st;
    if (lstat(sock_path, &st) != 0) return (errno == ENOENT) ? CM_ERR_IO : CM_ERR_IO;
    if (S_ISLNK(st.st_mode) || !S_ISSOCK(st.st_mode)) return CM_ERR_PERMS;
    if (st.st_uid != geteuid()) return CM_ERR_PERMS;
    if ((st.st_mode & 0077) != 0) return CM_ERR_PERMS;
    return 0;
}

static int cm_uds_verify_peercred(int fd, int64_t expected_uid, int64_t *out_uid) {
    uid_t want = (expected_uid >= 0) ? (uid_t)expected_uid : geteuid();
#if defined(__APPLE__)
    struct xucred cred;
    socklen_t len = sizeof(cred);
    if (getsockopt(fd, SOL_LOCAL, LOCAL_PEERCRED, &cred, &len) != 0 ||
        len != sizeof(cred) || cred.cr_version != XUCRED_VERSION) {
        return CM_ERR_PEERCRED;
    }
    if (cred.cr_uid != want) return CM_ERR_PEERCRED;
    *out_uid = (int64_t)cred.cr_uid;
    return 0;
#elif defined(__linux__)
    struct ucred cred;
    socklen_t len = sizeof(cred);
    if (getsockopt(fd, SOL_SOCKET, SO_PEERCRED, &cred, &len) != 0 ||
        len != sizeof(cred)) {
        return CM_ERR_PEERCRED;
    }
    if (cred.uid != want) return CM_ERR_PEERCRED;
    *out_uid = (int64_t)cred.uid;
    return 0;
#else
    (void)fd; (void)want; (void)out_uid;
    return CM_ERR_PEERCRED;
#endif
}

void *cm_uds_listen_0600(const char *path, size_t n, int64_t backlog) {
    struct sockaddr_un addr;
    if (n == 0 || backlog <= 0 || n >= sizeof(addr.sun_path)) {
        cm_uds_set_err(CM_ERR_IO);
        return NULL;
    }
    char *zp = cm_uds_z(path, n);
    if (!zp) {
        cm_uds_set_err(CM_ERR_IO);
        return NULL;
    }
    int pc = cm_uds_check_parent_dir(zp);
    if (pc != 0) {
        free(zp);
        cm_uds_set_err(pc);
        return NULL;
    }
    struct stat st;
    if (lstat(zp, &st) == 0) {
        if (S_ISLNK(st.st_mode) || !S_ISSOCK(st.st_mode) || st.st_uid != geteuid()) {
            free(zp);
            cm_uds_set_err(CM_ERR_PERMS);
            return NULL;
        }
        if (unlink(zp) != 0) {
            free(zp);
            cm_uds_set_err(CM_ERR_IO);
            return NULL;
        }
    }
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0) {
        free(zp);
        cm_uds_set_err(CM_ERR_IO);
        return NULL;
    }
    if (cm_uds_set_fd_flags(fd, 1) != 0) {
        close(fd);
        free(zp);
        cm_uds_set_err(CM_ERR_IO);
        return NULL;
    }
    memset(&addr, 0, sizeof(addr));
    addr.sun_family = AF_UNIX;
    memcpy(addr.sun_path, zp, n + 1);
    if (bind(fd, (struct sockaddr *)&addr, sizeof(addr)) != 0) {
        close(fd);
        free(zp);
        cm_uds_set_err(CM_ERR_IO);
        return NULL;
    }
    if (chmod(zp, 0600) != 0 || cm_uds_check_sock_perms(zp) != 0) {
        close(fd);
        (void)unlink(zp);
        free(zp);
        cm_uds_set_err(CM_ERR_PERMS);
        return NULL;
    }
    if (listen(fd, (int)(backlog > 1024 ? 1024 : backlog)) != 0) {
        close(fd);
        (void)unlink(zp);
        free(zp);
        cm_uds_set_err(CM_ERR_IO);
        return NULL;
    }
    cm_uds_listener *l = (cm_uds_listener *)calloc(1, sizeof(*l));
    if (!l) {
        close(fd);
        (void)unlink(zp);
        free(zp);
        cm_uds_set_err(CM_ERR_IO);
        return NULL;
    }
    l->fd = fd;
    memcpy(l->sock_path, zp, n + 1);
    free(zp);
    cm_uds_live_cnt++;
    return l;
}

void cm_uds_listener_close(void *p) {
    cm_uds_listener *l = (cm_uds_listener *)p;
    if (!l) return;
    if (l->fd >= 0) close(l->fd);
    if (l->sock_path[0] != '\0') (void)unlink(l->sock_path);
    free(l);
    cm_uds_live_cnt--;
}

static cm_uds_conn *cm_uds_make_conn(int64_t ctx, int rfd, int wfd, int is_client,
                                      const char *host, size_t hn, int64_t expected_uid, int64_t peer_uid) {
    if (ctx < 0 || ctx >= CM_UDS_MAXCTX || !cm_uds_ctx[ctx]) {
        cm_uds_set_err(CM_ERR_IO);
        return NULL;
    }
    if (cm_uds_ctx_is_client[ctx] != is_client) {
        cm_uds_set_err(CM_ERR_PROTO);
        return NULL;
    }
    char *zh = NULL;
    if (is_client) {
        if (hn == 0) { cm_uds_set_err(CM_ERR_IO); return NULL; }
        zh = cm_uds_z(host, hn);
        if (!zh || zh[0] == '.' || strstr(zh, "..") != NULL || strchr(zh, '*') != NULL) {
            free(zh);
            cm_uds_set_err(CM_ERR_IO);
            return NULL;
        }
    } else if (hn != 0) {
        cm_uds_set_err(CM_ERR_PROTO);
        return NULL;
    }

    cm_uds_conn *c = (cm_uds_conn *)calloc(1, sizeof(*c));
    if (!c) { free(zh); cm_uds_set_err(CM_ERR_IO); return NULL; }
    c->rfd = rfd;
    c->wfd = wfd;
    c->client = is_client;
    c->want_dir = is_client ? 2 : 1;
    c->expected_uid = expected_uid;
    c->peer_uid = peer_uid;

    c->ssl = SSL_new(cm_uds_ctx[ctx]);
    if (!c->ssl) {
        free(zh);
        free(c);
        cm_uds_set_err(CM_ERR_IO);
        return NULL;
    }
    BIO *rb = BIO_new_fd(rfd, BIO_NOCLOSE);
    BIO *wb = BIO_new_fd(wfd, BIO_NOCLOSE);
    if (!rb || !wb) {
        BIO_free(rb);
        BIO_free(wb);
        SSL_free(c->ssl);
        free(zh);
        free(c);
        cm_uds_set_err(CM_ERR_IO);
        return NULL;
    }
    SSL_set_bio(c->ssl, rb, wb);
    SSL_set_app_data(c->ssl, c);

    if (is_client) {
        if (SSL_set1_host(c->ssl, zh) != 1 || SSL_set_tlsext_host_name(c->ssl, zh) != 1) {
            SSL_free(c->ssl);
            free(zh);
            free(c);
            ERR_clear_error();
            cm_uds_set_err(CM_ERR_IO);
            return NULL;
        }
        free(zh);
        SSL_set_hostflags(c->ssl, X509_CHECK_FLAG_NO_PARTIAL_WILDCARDS | X509_CHECK_FLAG_NEVER_CHECK_SUBJECT);
        SSL_set_verify(c->ssl, SSL_VERIFY_PEER, NULL);
        SSL_set_connect_state(c->ssl);
    } else {
        SSL_set_verify(c->ssl, SSL_VERIFY_PEER | SSL_VERIFY_FAIL_IF_NO_PEER_CERT, NULL);
        SSL_set_accept_state(c->ssl);
    }
    cm_uds_live_cnt++;
    return c;
}

void cm_uds_conn_close(void *p) {
    cm_uds_conn *c = (cm_uds_conn *)p;
    if (!c) return;
    if (c->ssl) SSL_free(c->ssl);
    if (c->rfd > 2) close(c->rfd);
    if (c->wfd > 2 && c->wfd != c->rfd) close(c->wfd);
    free(c);
    cm_uds_live_cnt--;
}

void *cm_uds_accept_begin(int64_t ctx, void *lp, int64_t expected_uid) {
    cm_uds_listener *l = (cm_uds_listener *)lp;
    if (!l || l->fd < 0 || ctx < 0 || ctx >= CM_UDS_MAXCTX || !cm_uds_ctx[ctx]) {
        cm_uds_set_err(CM_ERR_IO);
        return NULL;
    }
    if (cm_uds_ctx_is_client[ctx] != 0) {
        cm_uds_set_err(CM_ERR_PROTO);
        return NULL;
    }
    int pc = cm_uds_check_parent_dir(l->sock_path);
    if (pc != 0) { cm_uds_set_err(pc); return NULL; }
    int sc = cm_uds_check_sock_perms(l->sock_path);
    if (sc != 0) { cm_uds_set_err(sc); return NULL; }

    int cfd = accept(l->fd, NULL, NULL);
    if (cfd < 0) {
        if (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR) {
            cm_uds_set_err(CM_ERR_AGAIN);
        } else {
            cm_uds_set_err(CM_ERR_IO);
        }
        return NULL;
    }
    if (cm_uds_set_fd_flags(cfd, 1) != 0) {
        close(cfd);
        cm_uds_set_err(CM_ERR_IO);
        return NULL;
    }
    int64_t puid = -1;
    if (cm_uds_verify_peercred(cfd, expected_uid, &puid) != 0) {
        close(cfd);
        cm_uds_set_err(CM_ERR_PEERCRED);
        return NULL;
    }
    cm_uds_conn *conn = cm_uds_make_conn(ctx, cfd, cfd, 0, "", 0, expected_uid, puid);
    if (!conn) {
        close(cfd);
        return NULL;
    }
    return conn;
}

void *cm_uds_connect_begin(int64_t ctx, const char *path, size_t pn, const char *host, size_t hn,
                           int64_t expected_uid) {
    struct sockaddr_un addr;
    if (pn == 0 || pn >= sizeof(addr.sun_path) || ctx < 0 || ctx >= CM_UDS_MAXCTX || !cm_uds_ctx[ctx]) {
        cm_uds_set_err(CM_ERR_IO);
        return NULL;
    }
    if (cm_uds_ctx_is_client[ctx] != 1) {
        cm_uds_set_err(CM_ERR_PROTO);
        return NULL;
    }
    char *zp = cm_uds_z(path, pn);
    if (!zp) { cm_uds_set_err(CM_ERR_IO); return NULL; }
    int pc = cm_uds_check_parent_dir(zp);
    if (pc != 0) { free(zp); cm_uds_set_err(pc); return NULL; }
    int sc = cm_uds_check_sock_perms(zp);
    if (sc != 0) { free(zp); cm_uds_set_err(sc); return NULL; }

    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0) { free(zp); cm_uds_set_err(CM_ERR_IO); return NULL; }
    if (cm_uds_set_fd_flags(fd, 1) != 0) { close(fd); free(zp); cm_uds_set_err(CM_ERR_IO); return NULL; }

    memset(&addr, 0, sizeof(addr));
    addr.sun_family = AF_UNIX;
    memcpy(addr.sun_path, zp, pn + 1);
    free(zp);

    int connecting = 0;
    if (connect(fd, (struct sockaddr *)&addr, sizeof(addr)) != 0) {
        if (errno == EINPROGRESS || errno == EAGAIN) {
            connecting = 1;
        } else {
            close(fd);
            cm_uds_set_err(CM_ERR_IO);
            return NULL;
        }
    }
    int64_t puid = -1;
    if (!connecting) {
        if (cm_uds_verify_peercred(fd, expected_uid, &puid) != 0) {
            close(fd);
            cm_uds_set_err(CM_ERR_PEERCRED);
            return NULL;
        }
    }
    cm_uds_conn *conn = cm_uds_make_conn(ctx, fd, fd, 1, host, hn, expected_uid, puid);
    if (!conn) {
        close(fd);
        return NULL;
    }
    conn->connecting = connecting;
    if (connecting) conn->want_dir = 2;
    return conn;
}

void *cm_uds_pipe_begin(int64_t ctx, int64_t rfd64, int64_t wfd64, const char *host, size_t hn,
                        int64_t expected_uid) {
    if (rfd64 < 0 || rfd64 > INT_MAX || wfd64 < 0 || wfd64 > INT_MAX) {
        if (rfd64 > 2 && rfd64 <= INT_MAX) close((int)rfd64);
        if (wfd64 > 2 && wfd64 <= INT_MAX && wfd64 != rfd64) close((int)wfd64);
        cm_uds_set_err(CM_ERR_IO);
        return NULL;
    }
    int rfd = (int)rfd64;
    int wfd = (int)wfd64;
    if (ctx < 0 || ctx >= CM_UDS_MAXCTX || !cm_uds_ctx[ctx]) {
        if (rfd > 2) close(rfd);
        if (wfd > 2 && wfd != rfd) close(wfd);
        cm_uds_set_err(CM_ERR_IO);
        return NULL;
    }
    int is_client = (hn > 0) ? 1 : 0;
    if (cm_uds_ctx_is_client[ctx] != is_client) {
        if (rfd > 2) close(rfd);
        if (wfd > 2 && wfd != rfd) close(wfd);
        cm_uds_set_err(CM_ERR_PROTO);
        return NULL;
    }
    struct stat st;
    if (fstat(rfd, &st) != 0) {
        if (rfd > 2) close(rfd);
        if (wfd > 2 && wfd != rfd) close(wfd);
        cm_uds_set_err(CM_ERR_IO);
        return NULL;
    }
    int is_sock = S_ISSOCK(st.st_mode) ? 1 : 0;
    int64_t puid = -1;
    if (is_sock) {
        struct sockaddr_storage ss;
        socklen_t slen = sizeof(ss);
        if (getsockname(rfd, (struct sockaddr *)&ss, &slen) != 0 || ss.ss_family != AF_UNIX) {
            if (rfd > 2) close(rfd);
            if (wfd > 2 && wfd != rfd) close(wfd);
            cm_uds_set_err(CM_ERR_PROTO);
            return NULL;
        }
        if (cm_uds_verify_peercred(rfd, expected_uid, &puid) != 0) {
            if (rfd > 2) close(rfd);
            if (wfd > 2 && wfd != rfd) close(wfd);
            cm_uds_set_err(CM_ERR_PEERCRED);
            return NULL;
        }
    } else if (S_ISFIFO(st.st_mode)) {
        uid_t want = (expected_uid >= 0) ? (uid_t)expected_uid : geteuid();
        if (st.st_uid != want) {
            if (rfd > 2) close(rfd);
            if (wfd > 2 && wfd != rfd) close(wfd);
            cm_uds_set_err(CM_ERR_PEERCRED);
            return NULL;
        }
        puid = (int64_t)st.st_uid;
    } else {
        if (rfd > 2) close(rfd);
        if (wfd > 2 && wfd != rfd) close(wfd);
        cm_uds_set_err(CM_ERR_IO);
        return NULL;
    }
    if (cm_uds_set_fd_flags(rfd, is_sock) != 0 || (wfd != rfd && cm_uds_set_fd_flags(wfd, is_sock) != 0)) {
        if (rfd > 2) close(rfd);
        if (wfd > 2 && wfd != rfd) close(wfd);
        cm_uds_set_err(CM_ERR_IO);
        return NULL;
    }
    cm_uds_conn *conn = cm_uds_make_conn(ctx, rfd, wfd, is_client, host, hn, expected_uid, puid);
    if (!conn) {
        if (rfd > 2) close(rfd);
        if (wfd > 2 && wfd != rfd) close(wfd);
        return NULL;
    }
    return conn;
}

int64_t cm_uds_handshake_step(void *p) {
    cm_uds_conn *c = (cm_uds_conn *)p;
    if (!c || !c->ssl) return CM_ERR_PROTO;
    if (c->failed) return (int64_t)c->failed;
    if (c->ready) return 1;

    if (c->connecting) {
        struct pollfd pfd;
        pfd.fd = c->wfd;
        pfd.events = POLLOUT;
        pfd.revents = 0;
        int pr = poll(&pfd, 1, 0);
        if (pr == 0 || (pr < 0 && (errno == EINTR || errno == EAGAIN))) {
            c->want_dir = 2;
            return CM_ERR_AGAIN;
        }
        if (pr < 0 || (pfd.revents & POLLNVAL)) { c->failed = CM_ERR_IO; return CM_ERR_IO; }
        int so_err = 0;
        socklen_t slen = sizeof(so_err);
        if (getsockopt(c->wfd, SOL_SOCKET, SO_ERROR, &so_err, &slen) != 0 || so_err != 0) {
            c->failed = CM_ERR_IO;
            return CM_ERR_IO;
        }
        int64_t puid = -1;
        if (cm_uds_verify_peercred(c->wfd, c->expected_uid, &puid) != 0) {
            c->failed = CM_ERR_PEERCRED;
            return CM_ERR_PEERCRED;
        }
        c->peer_uid = puid;
        c->connecting = 0;
    }

    ERR_clear_error();
    int r = SSL_do_handshake(c->ssl);
    if (r == 1) {
        if (SSL_version(c->ssl) != TLS1_3_VERSION) {
            c->failed = CM_ERR_PROTO;
            return CM_ERR_PROTO;
        }
#if OPENSSL_VERSION_NUMBER >= 0x30000000L
        X509 *peer = SSL_get1_peer_certificate(c->ssl);
#else
        X509 *peer = SSL_get_peer_certificate(c->ssl);
#endif
        int bad_cert = (peer == NULL) || (SSL_get_verify_result(c->ssl) != X509_V_OK);
        X509_free(peer);
        if (bad_cert) {
            c->failed = CM_ERR_VERIFY;
            return CM_ERR_VERIFY;
        }
        const unsigned char *alpn = NULL;
        unsigned int alen = 0;
        SSL_get0_alpn_selected(c->ssl, &alpn, &alen);
        if (!alpn || alen != 2 || memcmp(alpn, "h2", 2) != 0) {
            c->failed = CM_ERR_ALPN;
            return CM_ERR_ALPN;
        }
        c->ready = 1;
        c->want_dir = 1;
        return 1;
    }

    int se = SSL_get_error(c->ssl, r);
    if (se == SSL_ERROR_WANT_READ || se == SSL_ERROR_WANT_WRITE) {
        c->want_dir = (se == SSL_ERROR_WANT_WRITE) ? 2 : 1;
        return CM_ERR_AGAIN;
    }
    if (c->alpn_rejected) {
        ERR_clear_error();
        c->failed = CM_ERR_ALPN;
        return CM_ERR_ALPN;
    }
    unsigned long err = ERR_peek_error();
    int reason = err ? ERR_GET_REASON(err) : 0;
    ERR_clear_error();
    if (SSL_get_verify_result(c->ssl) != X509_V_OK ||
        reason == SSL_R_PEER_DID_NOT_RETURN_A_CERTIFICATE ||
        reason == SSL_R_CERTIFICATE_VERIFY_FAILED) {
        c->failed = CM_ERR_VERIFY;
        return CM_ERR_VERIFY;
    }
#ifdef SSL_R_TLSV1_ALERT_NO_APPLICATION_PROTOCOL
    if (reason == SSL_R_TLSV1_ALERT_NO_APPLICATION_PROTOCOL ||
        reason == SSL_R_NO_APPLICATION_PROTOCOL) {
        c->failed = CM_ERR_ALPN;
        return CM_ERR_ALPN;
    }
#endif
    c->failed = CM_ERR_PROTO;
    return CM_ERR_PROTO;
}

int64_t cm_uds_send_step(void *p, const uint8_t *b, size_t len, int64_t off, int64_t n) {
    cm_uds_conn *c = (cm_uds_conn *)p;
    if (off < 0 || n < 0 || n > CM_UDS_REC || (size_t)off > len || (size_t)n > len - (size_t)off) {
        return CM_ERR_PROTO;
    }
    if (!c || !c->ssl || c->failed || !c->ready) return CM_ERR_PROTO;
    if (n == 0) return 0;
    ERR_clear_error();
    int r = SSL_write(c->ssl, b + off, (int)n);
    if (r > 0) return (int64_t)r;
    int se = SSL_get_error(c->ssl, r);
    if (se == SSL_ERROR_WANT_READ || se == SSL_ERROR_WANT_WRITE) {
        c->want_dir = (se == SSL_ERROR_WANT_WRITE) ? 2 : 1;
        ERR_clear_error();
        return CM_ERR_AGAIN;
    }
    ERR_clear_error();
    c->failed = CM_ERR_PROTO;
    return CM_ERR_PROTO;
}

int64_t cm_uds_send_all_step(void *p, const uint8_t *b, size_t len, int64_t off, int64_t n) {
    cm_uds_conn *c = (cm_uds_conn *)p;
    if (!c || !c->ssl || c->failed || !c->ready) return CM_ERR_PROTO;
    if (off < 0 || n < 0 || (size_t)off > len || (size_t)n > len - (size_t)off) {
        return CM_ERR_PROTO;
    }
    if (n == 0) return 0;
    size_t cur = (size_t)off;
    size_t rem = (size_t)n;
    int64_t sent = 0;
    while (rem > 0) {
        size_t chunk = rem > CM_UDS_REC ? CM_UDS_REC : rem;
        ERR_clear_error();
        int r = SSL_write(c->ssl, b + cur, (int)chunk);
        if (r > 0) {
            cur += (size_t)r;
            rem -= (size_t)r;
            sent += (int64_t)r;
            continue;
        }
        int se = SSL_get_error(c->ssl, r);
        if (se == SSL_ERROR_WANT_READ || se == SSL_ERROR_WANT_WRITE) {
            c->want_dir = (se == SSL_ERROR_WANT_WRITE) ? 2 : 1;
            ERR_clear_error();
            return sent > 0 ? sent : CM_ERR_AGAIN;
        }
        ERR_clear_error();
        c->failed = CM_ERR_PROTO;
        return CM_ERR_PROTO;
    }
    return sent;
}

int64_t cm_uds_recv_into_step(void *p, uint8_t *b, size_t len, int64_t off, int64_t max_n) {
    cm_uds_conn *c = (cm_uds_conn *)p;
    if (!c || !c->ssl || c->failed || !c->ready) return CM_ERR_PROTO;
    if (off < 0 || max_n <= 0 || (size_t)off > len || (size_t)max_n > len - (size_t)off) {
        return CM_ERR_PROTO;
    }
    size_t m = (size_t)max_n > CM_UDS_REC ? CM_UDS_REC : (size_t)max_n;
    ERR_clear_error();
    int r = SSL_read(c->ssl, b + (size_t)off, (int)m);
    if (r > 0) return (int64_t)r;
    int se = SSL_get_error(c->ssl, r);
    if (se == SSL_ERROR_WANT_READ || se == SSL_ERROR_WANT_WRITE) {
        c->want_dir = (se == SSL_ERROR_WANT_WRITE) ? 2 : 1;
        ERR_clear_error();
        return CM_ERR_AGAIN;
    }
    if (se == SSL_ERROR_ZERO_RETURN) {
        ERR_clear_error();
        return CM_ERR_CLOSED;
    }
    unsigned long err = ERR_peek_error();
    int reason = err ? ERR_GET_REASON(err) : 0;
    ERR_clear_error();
#ifdef SSL_R_UNEXPECTED_EOF_WHILE_READING
    if (reason == SSL_R_UNEXPECTED_EOF_WHILE_READING) {
        c->failed = CM_ERR_TRUNC;
        return CM_ERR_TRUNC;
    }
#endif
    if (se == SSL_ERROR_SYSCALL && errno == 0) {
        c->failed = CM_ERR_TRUNC;
        return CM_ERR_TRUNC;
    }
    (void)reason;
    c->failed = CM_ERR_PROTO;
    return CM_ERR_PROTO;
}

int64_t cm_uds_recv_step(void *p, uint8_t *b, size_t len) {
    if (len == 0) return CM_ERR_PROTO;
    size_t m = len > CM_UDS_REC ? CM_UDS_REC : len;
    return cm_uds_recv_into_step(p, b, len, 0, (int64_t)m);
}

int64_t cm_uds_shutdown_step(void *p) {
    cm_uds_conn *c = (cm_uds_conn *)p;
    if (!c || !c->ssl || c->failed || !c->ready) return CM_ERR_PROTO;
    ERR_clear_error();
    int r = SSL_shutdown(c->ssl);
    if (r >= 0) return 0;
    int se = SSL_get_error(c->ssl, r);
    if (se == SSL_ERROR_WANT_READ || se == SSL_ERROR_WANT_WRITE) {
        c->want_dir = (se == SSL_ERROR_WANT_WRITE) ? 2 : 1;
        ERR_clear_error();
        return CM_ERR_AGAIN;
    }
    ERR_clear_error();
    return CM_ERR_PROTO;
}

int64_t cm_uds_version(void *p) {
    cm_uds_conn *c = (cm_uds_conn *)p;
    return (c && c->ssl && c->ready) ? (int64_t)SSL_version(c->ssl) : 0;
}

int64_t cm_uds_verify_code(void *p) {
    cm_uds_conn *c = (cm_uds_conn *)p;
    return (c && c->ssl) ? (int64_t)SSL_get_verify_result(c->ssl) : -1;
}

int64_t cm_uds_peer_uid(void *p) {
    cm_uds_conn *c = (cm_uds_conn *)p;
    return c ? c->peer_uid : -1;
}

int64_t cm_uds_alpn(void *p, uint8_t *b, size_t len) {
    cm_uds_conn *c = (cm_uds_conn *)p;
    if (!c || !c->ssl || !c->ready) return 0;
    const unsigned char *alpn = NULL;
    unsigned int alen = 0;
    SSL_get0_alpn_selected(c->ssl, &alpn, &alen);
    if (!alpn || alen == 0) return 0;
    size_t n = (size_t)alen > len ? len : (size_t)alen;
    if (n > 0) memcpy(b, alpn, n);
    return (int64_t)n;
}

int64_t cm_uds_socketpair_fds(uint8_t *out, size_t len) {
    if (len < 16) return CM_ERR_IO;
    int sv[2];
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, sv) != 0) return CM_ERR_IO;
    if (cm_uds_set_fd_flags(sv[0], 1) != 0 || cm_uds_set_fd_flags(sv[1], 1) != 0) {
        close(sv[0]);
        close(sv[1]);
        return CM_ERR_IO;
    }
    int64_t f0 = (int64_t)sv[0];
    int64_t f1 = (int64_t)sv[1];
    memcpy(out, &f0, 8);
    memcpy(out + 8, &f1, 8);
    return 0;
}

int64_t cm_uds_pipe_fds(uint8_t *out, size_t len) {
    if (len < 32) return CM_ERR_IO;
    int c2s[2], s2c[2];
    if (pipe(c2s) != 0) return CM_ERR_IO;
    if (pipe(s2c) != 0) {
        close(c2s[0]);
        close(c2s[1]);
        return CM_ERR_IO;
    }
    if (cm_uds_set_fd_flags(c2s[0], 0) != 0 || cm_uds_set_fd_flags(c2s[1], 0) != 0 ||
        cm_uds_set_fd_flags(s2c[0], 0) != 0 || cm_uds_set_fd_flags(s2c[1], 0) != 0) {
        close(c2s[0]); close(c2s[1]);
        close(s2c[0]); close(s2c[1]);
        return CM_ERR_IO;
    }
    int64_t fds[4] = { (int64_t)c2s[0], (int64_t)s2c[1], (int64_t)s2c[0], (int64_t)c2s[1] };
    memcpy(out, fds, 32);
    return 0;
}

int64_t cm_uds_fd_at(const uint8_t *buf, size_t len, int64_t idx) {
    if (!buf || idx < 0 || (size_t)idx >= len / 8) return -1;
    int64_t v = -1;
    memcpy(&v, buf + ((size_t)idx * 8), 8);
    return v;
}

int64_t cm_uds_fd_close(int64_t fd) {
    if (fd < 0 || fd > INT_MAX) return CM_ERR_IO;
    return close((int)fd) == 0 ? 0 : CM_ERR_IO;
}

static int64_t cm_uds_poll_fd(int fd, short events, int64_t max_wait_us) {
    if (fd < 0) return CM_ERR_IO;
    if (max_wait_us < 0) max_wait_us = 0;
    struct pollfd pfd;
    pfd.fd = fd;
    pfd.events = events;
    pfd.revents = 0;
#ifdef __linux__
    struct timespec ts;
    ts.tv_sec = (time_t)(max_wait_us / 1000000);
    ts.tv_nsec = (long)((max_wait_us % 1000000) * 1000L);
    int pr = ppoll(&pfd, 1, &ts, NULL);
#else
    int64_t ms64 = (max_wait_us + 999) / 1000;
    int tms = (max_wait_us <= 0) ? 0 : (ms64 > INT_MAX ? INT_MAX : (int)ms64);
    int pr = poll(&pfd, 1, tms);
#endif
    if (pr > 0) {
        if (pfd.revents & POLLNVAL) return CM_ERR_IO;
        return 1;
    }
    if (pr == 0 || (pr < 0 && (errno == EINTR || errno == EAGAIN))) return 0;
    return CM_ERR_IO;
}

int64_t cm_uds_poll_conn(void *p, int64_t max_wait_us) {
    cm_uds_conn *c = (cm_uds_conn *)p;
    if (!c || !c->ssl) return CM_ERR_PROTO;
    if (c->failed) return (int64_t)c->failed;
    if (!c->connecting && c->want_dir != 2 && SSL_pending(c->ssl) > 0) return 1;
    if (c->connecting || c->want_dir == 2) {
        return cm_uds_poll_fd(c->wfd, POLLOUT, max_wait_us);
    }
    return cm_uds_poll_fd(c->rfd, POLLIN, max_wait_us);
}

int64_t cm_uds_poll_listener(void *lp, int64_t max_wait_us) {
    cm_uds_listener *l = (cm_uds_listener *)lp;
    if (!l || l->fd < 0) return CM_ERR_IO;
    return cm_uds_poll_fd(l->fd, POLLIN, max_wait_us);
}

int64_t cm_aes256_gcm_seal(const uint8_t *key, size_t kn,
                           const uint8_t *nonce, size_t nn,
                           const uint8_t *aad, size_t an,
                           const uint8_t *pt, size_t ptn,
                           uint8_t *out, size_t outn) {
    if (kn != 32 || nn != 12 || ptn > CM_UDS_MAX_GCM || an > CM_UDS_MAX_GCM) return CM_ERR_CRYPTO;
    if (outn < ptn + 16) return CM_ERR_CRYPTO;

    uint8_t dummy = 0;
    const uint8_t *aad_p = (an == 0 || !aad) ? &dummy : aad;
    const uint8_t *pt_p = (ptn == 0 || !pt) ? &dummy : pt;

    EVP_CIPHER_CTX *ctx = EVP_CIPHER_CTX_new();
    if (!ctx) return CM_ERR_CRYPTO;

    int ok = 0;
    int outl = 0;
    int finl = 0;
    if (EVP_EncryptInit_ex(ctx, EVP_aes_256_gcm(), NULL, NULL, NULL) == 1 &&
        EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_GCM_SET_IVLEN, 12, NULL) == 1 &&
        EVP_EncryptInit_ex(ctx, NULL, NULL, key, nonce) == 1) {
        int aad_ok = (an == 0) ? 1 : (EVP_EncryptUpdate(ctx, NULL, &outl, aad_p, (int)an) == 1);
        int ct_ok = (ptn == 0) ? 1 : (EVP_EncryptUpdate(ctx, out, &outl, pt_p, (int)ptn) == 1);
        if (aad_ok && ct_ok &&
            EVP_EncryptFinal_ex(ctx, out + (ptn == 0 ? 0 : outl), &finl) == 1) {
            size_t written = (ptn == 0 ? 0 : (size_t)outl) + (size_t)finl;
            if (written == ptn &&
                EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_GCM_GET_TAG, 16, out + ptn) == 1) {
                ok = 1;
            }
        }
    }
    EVP_CIPHER_CTX_free(ctx);
    ERR_clear_error();
    if (!ok) {
        if (out && outn > 0) OPENSSL_cleanse(out, outn);
        return CM_ERR_CRYPTO;
    }
    return (int64_t)(ptn + 16);
}

int64_t cm_aes256_gcm_open(const uint8_t *key, size_t kn,
                           const uint8_t *nonce, size_t nn,
                           const uint8_t *aad, size_t an,
                           const uint8_t *sealed, size_t sn,
                           uint8_t *out, size_t outn) {
    if (kn != 32 || nn != 12 || sn < 16 || sn - 16 > CM_UDS_MAX_GCM || an > CM_UDS_MAX_GCM) {
        return CM_ERR_CRYPTO;
    }
    size_t ctn = sn - 16;
    if (outn < ctn) return CM_ERR_CRYPTO;

    uint8_t dummy = 0;
    const uint8_t *aad_p = (an == 0 || !aad) ? &dummy : aad;
    const uint8_t *ct_p = (ctn == 0 || !sealed) ? &dummy : sealed;
    uint8_t tag[16];
    memcpy(tag, sealed + ctn, 16);

    EVP_CIPHER_CTX *ctx = EVP_CIPHER_CTX_new();
    if (!ctx) {
        OPENSSL_cleanse(tag, sizeof(tag));
        return CM_ERR_CRYPTO;
    }

    int ok = 0;
    int outl = 0;
    int finl = 0;
    if (EVP_DecryptInit_ex(ctx, EVP_aes_256_gcm(), NULL, NULL, NULL) == 1 &&
        EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_GCM_SET_IVLEN, 12, NULL) == 1 &&
        EVP_DecryptInit_ex(ctx, NULL, NULL, key, nonce) == 1) {
        int aad_ok = (an == 0) ? 1 : (EVP_DecryptUpdate(ctx, NULL, &outl, aad_p, (int)an) == 1);
        int pt_ok = (ctn == 0) ? 1 : (EVP_DecryptUpdate(ctx, out, &outl, ct_p, (int)ctn) == 1);
        if (aad_ok && pt_ok &&
            EVP_CIPHER_CTX_ctrl(ctx, EVP_CTRL_GCM_SET_TAG, 16, tag) == 1 &&
            EVP_DecryptFinal_ex(ctx, out + (ctn == 0 ? 0 : outl), &finl) == 1) {
            size_t written = (ctn == 0 ? 0 : (size_t)outl) + (size_t)finl;
            if (written == ctn) ok = 1;
        }
    }
    EVP_CIPHER_CTX_free(ctx);
    OPENSSL_cleanse(tag, sizeof(tag));
    ERR_clear_error();
    if (!ok) {
        if (out && outn > 0) OPENSSL_cleanse(out, outn);
        return CM_ERR_CRYPTO;
    }
    return (int64_t)ctn;
}
