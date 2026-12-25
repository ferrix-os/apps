/* Independent loopback-only interop peer. Built by the opt-in host test,
 * never linked into Ferrgate. Requires OpenSSL 3.5 with QUIC and ML-KEM. */
#include <arpa/inet.h>
#include <openssl/err.h>
#include <openssl/quic.h>
#include <openssl/ssl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define CHECK(test) do { if (!(test)) { \
    fprintf(stderr, "OpenSSL peer failed at line %d: %s\n", __LINE__, #test); \
    ERR_print_errors_fp(stderr); exit(1); } } while (0)

static void request(SSL *conn, unsigned char method) {
    SSL *s = SSL_new_stream(conn, 0);
    CHECK(s);
    /* HEADERS, static GET or HEAD, https, /, literal :authority */
    unsigned char buf[] = {1,20,0,0,method,0xd7,0xc1,0x50,13,
                           'f','e','r','r','g','a','t','e','.','t','e','s','t'};
    CHECK(SSL_write(s, buf, sizeof(buf)) == (int)sizeof(buf));
    CHECK(SSL_stream_conclude(s, 0));
    unsigned char out[8192];
    size_t off = 0;
    for (;;) {
        CHECK(off < sizeof(out));
        int n = SSL_read(s, out + off, (int)(sizeof(out) - off));
        if (n <= 0) {
            CHECK(SSL_get_error(s, n) == SSL_ERROR_ZERO_RETURN);
            break;
        }
        off += (size_t)n;
    }
    CHECK(putchar((int)(off >> 8)) >= 0);
    CHECK(putchar((int)(off & 255)) >= 0);
    CHECK(fwrite(out, 1, off, stdout) == off);
    SSL_free(s);
}

int main(int argc, char **argv) {
    CHECK(argc == 3);
    alarm(12);
    SSL_CTX *ctx = SSL_CTX_new(OSSL_QUIC_client_method());
    CHECK(ctx);
    CHECK(SSL_CTX_set1_groups_list(ctx, "X25519MLKEM768"));
    CHECK(SSL_CTX_load_verify_locations(ctx, argv[2], NULL));
    SSL_CTX_set_verify(ctx, SSL_VERIFY_PEER, NULL);
    SSL *conn = SSL_new(ctx);
    CHECK(conn);
    CHECK(SSL_set1_host(conn, "ferrgate.test"));
    CHECK(SSL_set_tlsext_host_name(conn, "ferrgate.test"));
    CHECK(SSL_set_alpn_protos(conn, (const unsigned char *)"\x02h3", 3) == 0);
    CHECK(SSL_set_default_stream_mode(conn, SSL_DEFAULT_STREAM_MODE_NONE));
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    CHECK(fd >= 0);
    BIO *bio = BIO_new_dgram(fd, BIO_CLOSE);
    CHECK(bio);
    SSL_set_bio(conn, bio, bio);
    BIO_ADDR *peer = BIO_ADDR_new();
    unsigned char ip[] = {127,0,0,1};
    CHECK(peer && BIO_ADDR_rawmake(peer, AF_INET, ip, sizeof(ip), htons(atoi(argv[1]))));
    CHECK(SSL_set1_initial_peer_addr(conn, peer));
    BIO_ADDR_free(peer);
    CHECK(SSL_connect(conn) == 1);
    CHECK(SSL_get_verify_result(conn) == X509_V_OK);
    const unsigned char *p;
    unsigned int len;
    SSL_get0_alpn_selected(conn, &p, &len);
    CHECK(len == 2 && memcmp(p, "h3", 2) == 0);
    fprintf(stderr, "OpenSSL QUIC h3, verified ferrgate.test, %s, %s\n",
            SSL_get_cipher_name(conn), SSL_get0_group_name(conn));
    SSL *control = SSL_new_stream(conn, SSL_STREAM_FLAG_UNI);
    CHECK(control);
    const unsigned char settings[] = {0,4,0};
    CHECK(SSL_write(control, settings, sizeof(settings)) == 3);
    request(conn, 0xd1);
    /* The next packets are sealed with the next keys (RFC 9001, 6). It may
     * take HANDSHAKE_DONE, on its way still, before the peer allows it. */
    int moved = 0;
    for (int i = 0; i < 300 && !moved; i++) {
        CHECK(SSL_handle_events(conn) == 1);
        moved = SSL_key_update(conn, SSL_KEY_UPDATE_REQUESTED) == 1;
        if (!moved) {
            ERR_clear_error();
            usleep(10000);
        }
    }
    CHECK(moved);
    request(conn, 0xd2);
    SSL_free(control);
    SSL_free(conn);
    SSL_CTX_free(ctx);
    return 0;
}
