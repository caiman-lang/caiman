/* Lane 335 (DECISIONS 117.335), regression for a finding of the Opus validation: a TLS 1.3 post-handshake message (a NewSessionTicket)
   may span records, and while it is half received OpenSSL says the session is "in init" again. The shim must still read application
   data that follows. This driver includes the shim, runs a plain OpenSSL server over memory BIOs with 512-byte fragments and a
   3,000-byte ticket, and feeds the shim's client session one TLS record at a time. Run by prototype/tests/tls_ffi.rs under
   -fsanitize=address,undefined; argument 1 is the folder with ca.pem, cert.pem and key.pem. Output: one line. */
#include "cm_tls.c"

static int big_ticket(SSL *s, void *arg) {
    unsigned char big[3000];
    (void)arg;
    memset(big, 'A', sizeof big);
    return SSL_SESSION_set1_ticket_appdata(SSL_get_session(s), big, sizeof big) == 1 ? 1 : 0;
}

static SSL_TICKET_RETURN no_decrypt(SSL *s, SSL_SESSION *ss, const unsigned char *kn, size_t knl, SSL_TICKET_STATUS st, void *arg) {
    (void)s; (void)ss; (void)kn; (void)knl; (void)st; (void)arg;
    return SSL_TICKET_RETURN_IGNORE;
}

/* Moves what the server queued to the client one TLS record at a time; after each record the client reads. Returns the plaintext
   bytes the client received (and counts the reads that answered -2 in *bad). */
static int server_to_client(BIO *wb, void *cli, int *bad, int handshake_phase) {
    uint8_t buf[65536], app[64];
    int n = BIO_read(wb, buf, sizeof buf), at = 0, got = 0;
    if (n <= 0) return 0;
    while (at + 5 <= n) {
        int len = 5 + ((buf[at + 3] << 8) | buf[at + 4]);
        if (at + len > n) break;
        if (cm_tls_feed(cli, buf + at, (size_t)(n - at), 0, len) != len) { *bad += 1000; break; }
        at += len;
        if (handshake_phase) {
            if (cm_tls_handshake(cli, 1) < 0) *bad += 1000;
        } else {
            int64_t r = cm_tls_read(cli, app, sizeof app);
            if (r > 0) got += (int)r;
            else if (r < 0) *bad += 1;
        }
    }
    return got;
}

int main(int argc, char **argv) {
    char cert[512], key[512], ca[512];
    SSL_CTX *sctx;
    SSL *srv;
    BIO *srb, *swb;
    void *cli;
    int64_t cid;
    int bad = 0, i, got = 0;
    uint8_t buf[65536];
    if (argc < 2) return 2;
    snprintf(cert, sizeof cert, "%s/cert.pem", argv[1]);
    snprintf(key, sizeof key, "%s/key.pem", argv[1]);
    snprintf(ca, sizeof ca, "%s/ca.pem", argv[1]);
    sctx = SSL_CTX_new(TLS_server_method());
    if (!sctx || SSL_CTX_use_certificate_chain_file(sctx, cert) != 1 || SSL_CTX_use_PrivateKey_file(sctx, key, SSL_FILETYPE_PEM) != 1) return 3;
    SSL_CTX_set_max_send_fragment(sctx, 512);
    SSL_CTX_set_num_tickets(sctx, 1);
    SSL_CTX_set_session_ticket_cb(sctx, big_ticket, no_decrypt, NULL);
    srv = SSL_new(sctx);
    srb = BIO_new(BIO_s_mem());
    swb = BIO_new(BIO_s_mem());
    SSL_set_bio(srv, srb, swb);
    SSL_set_accept_state(srv);
    cid = cm_tls_ctx_client(ca, strlen(ca));
    cli = cm_tls_new(cid, "localhost", 9);
    if (!cli) return 4;
    for (i = 0; i < 40 && !(((cm_tls *)cli)->ready && SSL_is_init_finished(srv)); i++) {
        int64_t n;
        cm_tls_handshake(cli, 1);
        n = cm_tls_out(cli, buf, sizeof buf, 16384);
        if (n > 0) BIO_write(srb, buf, (int)n);
        SSL_do_handshake(srv);
        /* Once the client has finished its side, what the server sends next is post-handshake (tickets): read after every record. */
        server_to_client(swb, cli, &bad, !((cm_tls *)cli)->ready);
    }
    if (!((cm_tls *)cli)->ready) { printf("handshake did not finish\n"); return 5; }
    /* The ticket (3,000 bytes in 512-byte records) and then four bytes of data. */
    if (SSL_write(srv, "data", 4) != 4) return 6;
    got = server_to_client(swb, cli, &bad, 0);
    printf("ticket split across records: data %d, reads that answered an error %d, version %d\n", got, bad, (int)cm_tls_version(cli));
    cm_tls_free(cli);
    SSL_free(srv);
    SSL_CTX_free(sctx);
    return (got == 4 && bad == 0) ? 0 : 1;
}
