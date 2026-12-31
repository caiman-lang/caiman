/* Lane 482 (DECISIONS 117.482, B-1592): the protocol floor of the contexts the TLS shim makes, without a server.
   It includes std/tls/cm_tls.c (so the static cm_new_ctx is reachable), makes a client and a server context with it and prints the
   minimum and maximum protocol version each context holds, as decimal numbers (TLS 1.2 is 771, TLS 1.3 is 772). The OpenSSL
   configuration the process reads is the one OPENSSL_CONF names; the test sets it on the child only. Built by tls_ffi.rs with cc. */
#include "../../../std/tls/cm_tls.c"

int main(void) {
    SSL_CTX *c = cm_new_ctx(TLS_client_method());
    SSL_CTX *s = cm_new_ctx(TLS_server_method());
    if (!c || !s) {
        printf("context failed client %d server %d\n", c != NULL, s != NULL);
        return 1;
    }
    /* the getters are macros over SSL_CTX_ctrl and answer a long in OpenSSL 3 and an int in 1.1.1: cast to long for both */
    printf("client min %ld max %ld server min %ld max %ld\n", (long)SSL_CTX_get_min_proto_version(c), (long)SSL_CTX_get_max_proto_version(c),
           (long)SSL_CTX_get_min_proto_version(s), (long)SSL_CTX_get_max_proto_version(s));
    SSL_CTX_free(c);
    SSL_CTX_free(s);
    return 0;
}
