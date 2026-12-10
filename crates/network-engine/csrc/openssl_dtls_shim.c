/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Hardened OpenSSL 3/4 C11 shim for:
 *  - CSPRNG, SHA-1, SHA-256, MD5, HMAC-SHA1, reusable AES-128-CTR context
 *  - DTLS 1.2 + use_srtp (RFC 5764) with portable datagram-queue BIO (MTU 1200) & timeout retransmit
 *  - TLS 1.2/1.3 client & test-server over memory BIOs (for real wss:// signaling)
 */

#include <limits.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifdef _WIN32
#include <winsock2.h>
#include <windows.h>
#else
#include <pthread.h>
#include <sys/time.h>
#endif

#include <openssl/bio.h>
#include <openssl/ec.h>
#include <openssl/err.h>
#include <openssl/evp.h>
#include <openssl/hmac.h>
#include <openssl/pem.h>
#include <openssl/rand.h>
#include <openssl/srtp.h>
#include <openssl/ssl.h>
#include <openssl/x509.h>
#include <openssl/x509v3.h>

/* ---------------- Basic Crypto Primitives ---------------- */

int b2b_rand_bytes(uint8_t *buf, size_t len) {
    if (len == 0) return 0;
    if (!buf || len > (size_t)INT_MAX) return -1;
    return RAND_bytes(buf, (int)len) == 1 ? 0 : -1;
}

int b2b_sha1(const uint8_t *data, size_t len, uint8_t out[20]) {
    if (!out || (!data && len > 0)) return -1;
    unsigned int out_len = 0;
    return EVP_Digest(data, len, out, &out_len, EVP_sha1(), NULL) == 1 && out_len == 20 ? 0 : -1;
}

int b2b_sha256(const uint8_t *data, size_t len, uint8_t out[32]) {
    if (!out || (!data && len > 0)) return -1;
    unsigned int out_len = 0;
    return EVP_Digest(data, len, out, &out_len, EVP_sha256(), NULL) == 1 && out_len == 32 ? 0 : -1;
}

int b2b_md5(const uint8_t *data, size_t len, uint8_t out[16]) {
    if (!out || (!data && len > 0)) return -1;
    unsigned int out_len = 0;
    return EVP_Digest(data, len, out, &out_len, EVP_md5(), NULL) == 1 && out_len == 16 ? 0 : -1;
}

int b2b_hmac_sha1(
    const uint8_t *key,
    size_t key_len,
    const uint8_t *data,
    size_t data_len,
    uint8_t out[20]
) {
    if (!out || (!key && key_len > 0) || (!data && data_len > 0)) return -1;
    if (key_len > (size_t)INT_MAX) return -1;
    unsigned int out_len = 20;
    if (!HMAC(EVP_sha1(), key, (int)key_len, data, data_len, out, &out_len)) {
        return -1;
    }
    return out_len == 20 ? 0 : -1;
}

/* Reusable AES-128-CTR context to avoid per-packet EVP_CIPHER_CTX heap allocs on SRTP hot path */
typedef struct B2BAesCtrCtx {
    EVP_CIPHER_CTX *ctx;
    uint8_t key[16];
} B2BAesCtrCtx;

B2BAesCtrCtx *b2b_aes_ctx_new(const uint8_t key[16]) {
    if (!key) return NULL;
    B2BAesCtrCtx *c = (B2BAesCtrCtx *)calloc(1, sizeof(B2BAesCtrCtx));
    if (!c) return NULL;
    c->ctx = EVP_CIPHER_CTX_new();
    if (!c->ctx) {
        free(c);
        return NULL;
    }
    memcpy(c->key, key, 16);
    return c;
}

int b2b_aes_ctx_crypt(
    B2BAesCtrCtx *c,
    const uint8_t iv[16],
    const uint8_t *in,
    size_t len,
    uint8_t *out
) {
    if (!c || !c->ctx || !iv) return -1;
    if (len == 0) return 0;
    if (!in || !out || len > (size_t)INT_MAX) return -1;
    int outl1 = 0;
    int outl2 = 0;
    if (EVP_EncryptInit_ex(c->ctx, EVP_aes_128_ctr(), NULL, c->key, iv) != 1) return -1;
    if (EVP_CIPHER_CTX_set_padding(c->ctx, 0) != 1) return -1;
    if (EVP_EncryptUpdate(c->ctx, out, &outl1, in, (int)len) != 1) return -1;
    if (EVP_EncryptFinal_ex(c->ctx, out + outl1, &outl2) != 1) return -1;
    return ((size_t)(outl1 + outl2) == len) ? 0 : -1;
}

void b2b_aes_ctx_free(B2BAesCtrCtx *c) {
    if (!c) return;
    if (c->ctx) EVP_CIPHER_CTX_free(c->ctx);
    memset(c->key, 0, sizeof(c->key));
    free(c);
}

int b2b_aes_128_ctr(
    const uint8_t key[16],
    const uint8_t iv[16],
    const uint8_t *in,
    size_t len,
    uint8_t *out
) {
    if (!key || !iv) return -1;
    if (len == 0) return 0;
    if (!in || !out || len > (size_t)INT_MAX) return -1;
    B2BAesCtrCtx *c = b2b_aes_ctx_new(key);
    if (!c) return -1;
    int rc = b2b_aes_ctx_crypt(c, iv, in, len, out);
    b2b_aes_ctx_free(c);
    return rc;
}

/* ---------------- Portable Datagram-Queue BIO (OpenSSL 3.0.13+ & 4.x) ---------------- */

#define B2B_DGRAM_QUEUE_CAP 64
#define B2B_DGRAM_MAX_LEN   4096

typedef struct B2BDgramSlot {
    uint8_t data[B2B_DGRAM_MAX_LEN];
    size_t len;
} B2BDgramSlot;

typedef struct B2BDgramQueue {
    B2BDgramSlot slots[B2B_DGRAM_QUEUE_CAP];
    size_t head;
    size_t count;
} B2BDgramQueue;

static int dgram_q_push(B2BDgramQueue *q, const uint8_t *buf, size_t len) {
    if (!q || !buf || len == 0 || len > B2B_DGRAM_MAX_LEN) return -1;
    if (q->count >= B2B_DGRAM_QUEUE_CAP) {
        /* Drop oldest queued datagram on overflow rather than stalling */
        q->head = (q->head + 1) % B2B_DGRAM_QUEUE_CAP;
        q->count--;
    }
    size_t idx = (q->head + q->count) % B2B_DGRAM_QUEUE_CAP;
    memcpy(q->slots[idx].data, buf, len);
    q->slots[idx].len = len;
    q->count++;
    return (int)len;
}

static int dgram_q_pop(B2BDgramQueue *q, uint8_t *out, size_t cap, size_t *out_len) {
    if (!q || !out_len) return -1;
    *out_len = 0;
    if (q->count == 0) return 0;
    B2BDgramSlot *slot = &q->slots[q->head];
    size_t n = slot->len;
    if (!out || n > cap) return -1;
    memcpy(out, slot->data, n);
    *out_len = n;
    q->head = (q->head + 1) % B2B_DGRAM_QUEUE_CAP;
    q->count--;
    return 1;
}

static int dgram_bio_write(BIO *b, const char *in, int inl) {
    B2BDgramQueue *q = (B2BDgramQueue *)BIO_get_data(b);
    if (!q || !in || inl <= 0) return -1;
    BIO_clear_retry_flags(b);
    return dgram_q_push(q, (const uint8_t *)in, (size_t)inl);
}

static int dgram_bio_read(BIO *b, char *out, int outl) {
    B2BDgramQueue *q = (B2BDgramQueue *)BIO_get_data(b);
    if (!q || !out || outl <= 0) return -1;
    BIO_clear_retry_flags(b);
    if (q->count == 0) {
        BIO_set_retry_read(b);
        return -1;
    }
    B2BDgramSlot *slot = &q->slots[q->head];
    size_t copy_len = slot->len < (size_t)outl ? slot->len : (size_t)outl;
    memcpy(out, slot->data, copy_len);
    q->head = (q->head + 1) % B2B_DGRAM_QUEUE_CAP;
    q->count--;
    return (int)copy_len;
}

static long dgram_bio_ctrl(BIO *b, int cmd, long num, void *ptr) {
    B2BDgramQueue *q = (B2BDgramQueue *)BIO_get_data(b);
    (void)num;
    (void)ptr;
    switch (cmd) {
        case BIO_CTRL_FLUSH:
        case BIO_CTRL_DGRAM_SET_NEXT_TIMEOUT:
        case BIO_CTRL_DGRAM_SET_RECV_TIMEOUT:
            return 1;
        case BIO_CTRL_DGRAM_GET_MTU:
        case BIO_CTRL_DGRAM_QUERY_MTU:
            return 1200;
        case BIO_CTRL_DGRAM_GET_MTU_OVERHEAD:
            return 28; /* IPv4 + UDP header */
        case BIO_CTRL_PENDING:
            if (!q || q->count == 0) return 0;
            return (long)q->slots[q->head].len;
        case BIO_CTRL_WPENDING:
            return 0;
        case BIO_CTRL_EOF:
            return 0;
        default:
            return 0;
    }
}

static int dgram_bio_new(BIO *b) {
    B2BDgramQueue *q = (B2BDgramQueue *)calloc(1, sizeof(B2BDgramQueue));
    if (!q) return 0;
    BIO_set_data(b, q);
    BIO_set_init(b, 1);
    return 1;
}

static int dgram_bio_free(BIO *b) {
    if (!b) return 0;
    B2BDgramQueue *q = (B2BDgramQueue *)BIO_get_data(b);
    if (q) {
        free(q);
        BIO_set_data(b, NULL);
    }
    return 1;
}

static BIO_METHOD *g_dgram_bio_meth = NULL;

static void init_dgram_bio_method_impl(void) {
    int idx = BIO_get_new_index();
    if (idx < 0) return;
    BIO_METHOD *m = BIO_meth_new(BIO_TYPE_SOURCE_SINK | idx, "b2b_dgram_queue");
    if (!m) return;
    BIO_meth_set_write(m, dgram_bio_write);
    BIO_meth_set_read(m, dgram_bio_read);
    BIO_meth_set_ctrl(m, dgram_bio_ctrl);
    BIO_meth_set_create(m, dgram_bio_new);
    BIO_meth_set_destroy(m, dgram_bio_free);
    g_dgram_bio_meth = m;
}

#ifdef _WIN32
static INIT_ONCE g_dgram_bio_once = INIT_ONCE_STATIC_INIT;
static BOOL CALLBACK init_dgram_bio_win_cb(PINIT_ONCE once, PVOID param, PVOID *ctx) {
    (void)once;
    (void)param;
    (void)ctx;
    init_dgram_bio_method_impl();
    return TRUE;
}
static const BIO_METHOD *get_dgram_bio_method(void) {
    InitOnceExecuteOnce(&g_dgram_bio_once, init_dgram_bio_win_cb, NULL, NULL);
    return g_dgram_bio_meth;
}
#else
static pthread_once_t g_dgram_bio_once = PTHREAD_ONCE_INIT;
static const BIO_METHOD *get_dgram_bio_method(void) {
    pthread_once(&g_dgram_bio_once, init_dgram_bio_method_impl);
    return g_dgram_bio_meth;
}
#endif

/* ---------------- Ephemeral Cert & DTLS 1.2 + use_srtp ---------------- */

static int format_cert_fingerprint(const X509 *cert, char *out, size_t cap) {
    if (!cert || !out || cap < 96) return -1;
    uint8_t md[32];
    unsigned int md_len = 0;
    if (X509_digest(cert, EVP_sha256(), md, &md_len) != 1 || md_len != 32) {
        return -1;
    }
    size_t pos = 0;
    for (unsigned int i = 0; i < md_len; i++) {
        int written = snprintf(
            out + pos,
            cap - pos,
            (i + 1 < md_len) ? "%02X:" : "%02X",
            md[i]
        );
        if (written < 0 || pos + (size_t)written >= cap) return -1;
        pos += (size_t)written;
    }
    out[pos] = '\0';
    return 0;
}

static int dtls_verify_accept_self_signed(int preverify_ok, X509_STORE_CTX *ctx) {
    (void)preverify_ok;
    (void)ctx;
    return 1;
}

static int generate_ephemeral_cert(
    const char *cn,
    const char *san_ext,
    EVP_PKEY **pkey_out,
    X509 **cert_out
) {
    EVP_PKEY *pkey = EVP_EC_gen("P-256");
    if (!pkey) return -1;

    X509 *x509 = X509_new();
    if (!x509) {
        EVP_PKEY_free(pkey);
        return -1;
    }
    X509_set_version(x509, 2);

    uint8_t serial_bytes[8];
    if (RAND_bytes(serial_bytes, sizeof(serial_bytes)) != 1) {
        X509_free(x509);
        EVP_PKEY_free(pkey);
        return -1;
    }
    uint64_t serial = 0;
    for (int i = 0; i < 8; i++) serial = (serial << 8) | serial_bytes[i];
    serial &= 0x7FFFFFFFFFFFFFFFULL;
    if (serial == 0) serial = 1;
    ASN1_INTEGER_set_uint64(X509_get_serialNumber(x509), serial);

    X509_gmtime_adj(X509_getm_notBefore(x509), -300);
    X509_gmtime_adj(X509_getm_notAfter(x509), 86400L * 7L);
    X509_set_pubkey(x509, pkey);

    X509_NAME *name = X509_get_subject_name(x509);
    X509_NAME_add_entry_by_txt(
        name, "CN", MBSTRING_ASC, (const unsigned char *)(cn ? cn : "B2B-Connect-Peer"), -1, -1, 0
    );
    X509_set_issuer_name(x509, name);

    if (san_ext && san_ext[0] != '\0') {
        X509V3_CTX v3ctx;
        X509V3_set_ctx_nodb(&v3ctx);
        X509V3_set_ctx(&v3ctx, x509, x509, NULL, NULL, 0);
        X509_EXTENSION *ex = X509V3_EXT_conf_nid(NULL, &v3ctx, NID_subject_alt_name, san_ext);
        if (ex) {
            X509_add_ext(x509, ex, -1);
            X509_EXTENSION_free(ex);
        }
        X509_EXTENSION *bc = X509V3_EXT_conf_nid(NULL, &v3ctx, NID_basic_constraints, "critical,CA:TRUE");
        if (bc) {
            X509_add_ext(x509, bc, -1);
            X509_EXTENSION_free(bc);
        }
    }

    if (X509_sign(x509, pkey, EVP_sha256()) == 0) {
        X509_free(x509);
        EVP_PKEY_free(pkey);
        return -1;
    }

    *pkey_out = pkey;
    *cert_out = x509;
    return 0;
}

typedef struct B2BDtls {
    SSL_CTX *ctx;
    SSL *ssl;
    BIO *rbio;
    BIO *wbio;
    int is_server;
    int handshake_done;
    int aborted;
} B2BDtls;

B2BDtls *b2b_dtls_new(int is_server, char *fingerprint_out, size_t fp_cap) {
    if (!fingerprint_out || fp_cap < 96) return NULL;
    B2BDtls *d = (B2BDtls *)calloc(1, sizeof(B2BDtls));
    if (!d) return NULL;
    d->is_server = is_server ? 1 : 0;

    d->ctx = SSL_CTX_new(is_server ? DTLS_server_method() : DTLS_client_method());
    if (!d->ctx) goto fail;

    if (SSL_CTX_set_min_proto_version(d->ctx, DTLS1_2_VERSION) != 1) goto fail;
    if (SSL_CTX_set_tlsext_use_srtp(d->ctx, "SRTP_AES128_CM_SHA1_80") != 0) goto fail;

    EVP_PKEY *pkey = NULL;
    X509 *cert = NULL;
    if (generate_ephemeral_cert("B2B-Connect-Peer", NULL, &pkey, &cert) != 0) goto fail;

    int cert_ok = (SSL_CTX_use_certificate(d->ctx, cert) == 1) &&
                  (SSL_CTX_use_PrivateKey(d->ctx, pkey) == 1) &&
                  (SSL_CTX_check_private_key(d->ctx) == 1);
    int fp_ok = format_cert_fingerprint(cert, fingerprint_out, fp_cap) == 0;
    X509_free(cert);
    EVP_PKEY_free(pkey);
    if (!cert_ok || !fp_ok) goto fail;

    SSL_CTX_set_verify(
        d->ctx,
        SSL_VERIFY_PEER | SSL_VERIFY_FAIL_IF_NO_PEER_CERT,
        dtls_verify_accept_self_signed
    );
    SSL_CTX_set_read_ahead(d->ctx, 1);

    d->ssl = SSL_new(d->ctx);
    if (!d->ssl) goto fail;

    const BIO_METHOD *bio_meth = get_dgram_bio_method();
    if (!bio_meth) goto fail;

    d->rbio = BIO_new(bio_meth);
    d->wbio = BIO_new(bio_meth);
    if (!d->rbio || !d->wbio) {
        if (d->rbio) BIO_free(d->rbio);
        if (d->wbio) BIO_free(d->wbio);
        goto fail;
    }
    SSL_set_bio(d->ssl, d->rbio, d->wbio);
    SSL_set_options(d->ssl, SSL_OP_NO_QUERY_MTU);
    DTLS_set_link_mtu(d->ssl, 1200);
    SSL_set_mtu(d->ssl, 1200);

    if (d->is_server) {
        SSL_set_accept_state(d->ssl);
    } else {
        SSL_set_connect_state(d->ssl);
    }

    return d;

fail:
    if (d->ssl) SSL_free(d->ssl);
    if (d->ctx) SSL_CTX_free(d->ctx);
    free(d);
    return NULL;
}

void b2b_dtls_abort(B2BDtls *d) {
    if (!d) return;
    d->aborted = 1;
    d->handshake_done = 0;
}

int b2b_dtls_pop_tx_datagram(B2BDtls *d, uint8_t *out, size_t out_cap, size_t *out_len) {
    if (!d || !d->wbio || !out_len) return -1;
    B2BDgramQueue *q = (B2BDgramQueue *)BIO_get_data(d->wbio);
    return dgram_q_pop(q, out, out_cap, out_len);
}

/* Advance DTLS 1.2 handshake; caller drains discrete MTU-safe datagrams via b2b_dtls_pop_tx_datagram.
 * Returns: 1 = complete, 0 = in progress, -1 = fatal error / aborted. */
int b2b_dtls_step(B2BDtls *d, const uint8_t *in_pkt, size_t in_len) {
    if (!d || d->aborted) return -1;
    if (in_len > (size_t)B2B_DGRAM_MAX_LEN) return -1;
    if (in_pkt && in_len > 0) {
        B2BDgramQueue *rq = (B2BDgramQueue *)BIO_get_data(d->rbio);
        if (dgram_q_push(rq, in_pkt, in_len) <= 0) return -1;
    }

    if (d->handshake_done) {
        return 1;
    }

    ERR_clear_error();
    int ret = SSL_do_handshake(d->ssl);
    if (ret == 1) {
        d->handshake_done = 1;
        return 1;
    }
    int err = SSL_get_error(d->ssl, ret);
    if (err == SSL_ERROR_WANT_READ || err == SSL_ERROR_WANT_WRITE) {
        return 0;
    }
    return -1;
}

/* Query DTLS retransmit timer remaining in ms (-1 if no timer active). */
int b2b_dtls_get_timeout_ms(B2BDtls *d) {
    if (!d || d->aborted || d->handshake_done) return -1;
    struct timeval tv;
    memset(&tv, 0, sizeof(tv));
    if (DTLSv1_get_timeout(d->ssl, &tv) == 1) {
        long ms = (long)tv.tv_sec * 1000L + (long)tv.tv_usec / 1000L;
        return ms < 0 ? 0 : (int)ms;
    }
    return -1;
}

/* Fire DTLSv1_handle_timeout so lost flights retransmit on both client and server.
 * Returns: 1 = retransmitted, 0 = not expired / no timer, -1 = fatal error. */
int b2b_dtls_handle_timeout(B2BDtls *d) {
    if (!d || d->aborted || d->handshake_done) return 0;
    ERR_clear_error();
    return DTLSv1_handle_timeout(d->ssl);
}

int b2b_dtls_peer_fingerprint(B2BDtls *d, char *fp_out, size_t fp_cap) {
    if (!d || d->aborted || !d->handshake_done || !fp_out) return -1;
    X509 *peer = SSL_get1_peer_certificate(d->ssl);
    if (!peer) return -1;
    int rc = format_cert_fingerprint(peer, fp_out, fp_cap);
    X509_free(peer);
    return rc;
}

/* Export 60 bytes of RFC 5764 SRTP keying material:
 * client_key(16) || server_key(16) || client_salt(14) || server_salt(14). */
int b2b_dtls_export_srtp_keys(B2BDtls *d, uint8_t out[60]) {
    if (!d || d->aborted || !d->handshake_done || !out) return -1;
    SRTP_PROTECTION_PROFILE *prof = SSL_get_selected_srtp_profile(d->ssl);
    if (!prof || strcmp(prof->name, "SRTP_AES128_CM_SHA1_80") != 0) {
        return -1;
    }
    int ok = SSL_export_keying_material(
        d->ssl,
        out,
        60,
        "EXTRACTOR-dtls_srtp",
        19,
        NULL,
        0,
        0
    );
    return ok == 1 ? 0 : -1;
}

/* Encrypt a sideband control/sync datagram; caller pops output via b2b_dtls_pop_tx_datagram. */
int b2b_dtls_send_app(B2BDtls *d, const uint8_t *plain, size_t plain_len) {
    if (!d || d->aborted || !d->handshake_done || !plain || plain_len == 0 || plain_len > 1100) {
        return -1;
    }
    ERR_clear_error();
    int w = SSL_write(d->ssl, plain, (int)plain_len);
    return w > 0 ? 0 : -1;
}

/* Decrypt an incoming DTLS control datagram. Any retransmit replies are queued on wbio.
 * Returns: 1 = plaintext received, 0 = no app payload (retransmit/ignored), -1 = fatal/aborted. */
int b2b_dtls_recv_app(
    B2BDtls *d,
    const uint8_t *in_dgram,
    size_t in_len,
    uint8_t *plain_out,
    size_t plain_cap,
    size_t *plain_len
) {
    if (!d || d->aborted || !d->handshake_done || !plain_out || !plain_len || plain_cap == 0) {
        return -1;
    }
    if (plain_cap > (size_t)INT_MAX || in_len > (size_t)B2B_DGRAM_MAX_LEN) return -1;
    *plain_len = 0;

    if (in_dgram && in_len > 0) {
        B2BDgramQueue *rq = (B2BDgramQueue *)BIO_get_data(d->rbio);
        if (dgram_q_push(rq, in_dgram, in_len) <= 0) return -1;
    }
    ERR_clear_error();
    int r = SSL_read(d->ssl, plain_out, (int)plain_cap);
    if (r > 0) {
        *plain_len = (size_t)r;
        return 1;
    }
    int err = SSL_get_error(d->ssl, r);
    if (err == SSL_ERROR_WANT_READ || err == SSL_ERROR_WANT_WRITE) {
        return 0;
    }
    return -1;
}

void b2b_dtls_free(B2BDtls *d) {
    if (!d) return;
    if (d->ssl) SSL_free(d->ssl);
    if (d->ctx) SSL_CTX_free(d->ctx);
    free(d);
}

/* ---------------- Real TLS 1.2/1.3 Client & Test Server (for wss://) ---------------- */

typedef struct B2BTls {
    SSL_CTX *ctx;
    SSL *ssl;
    BIO *rbio;
    BIO *wbio;
} B2BTls;

#ifdef _WIN32
#include <wincrypt.h>
#ifdef X509_NAME
#undef X509_NAME
#endif
#ifdef X509_EXTENSIONS
#undef X509_EXTENSIONS
#endif
#ifdef X509_CERT_PAIR
#undef X509_CERT_PAIR
#endif
static void load_windows_root_store(SSL_CTX *ctx) {
    HCERTSTORE store = CertOpenSystemStoreA(0, "ROOT");
    if (!store) return;
    X509_STORE *xstore = SSL_CTX_get_cert_store(ctx);
    PCCERT_CONTEXT pcert = NULL;
    while ((pcert = CertEnumCertificatesInStore(store, pcert)) != NULL) {
        const unsigned char *der = pcert->pbCertEncoded;
        X509 *x = d2i_X509(NULL, &der, (long)pcert->cbCertEncoded);
        if (x) {
            X509_STORE_add_cert(xstore, x);
            X509_free(x);
        }
    }
    CertCloseStore(store, 0);
}
#endif

static int is_ip_literal(const char *host) {
    if (!host || host[0] == '\0') return 0;
    if (strchr(host, ':') != NULL) return 1; /* IPv6 literal */
    int dots = 0;
    for (const char *p = host; *p; p++) {
        if (*p == '.') {
            dots++;
        } else if (*p < '0' || *p > '9') {
            return 0;
        }
    }
    return dots == 3;
}

B2BTls *b2b_tls_client_new(const char *host, const char *ca_file) {
    if (!host || host[0] == '\0') return NULL;
    B2BTls *t = (B2BTls *)calloc(1, sizeof(B2BTls));
    if (!t) return NULL;

    t->ctx = SSL_CTX_new(TLS_client_method());
    if (!t->ctx) goto fail;
    if (SSL_CTX_set_min_proto_version(t->ctx, TLS1_2_VERSION) != 1) goto fail;

    if (ca_file && ca_file[0] != '\0') {
        if (SSL_CTX_load_verify_locations(t->ctx, ca_file, NULL) != 1) goto fail;
    } else {
        (void)SSL_CTX_set_default_verify_paths(t->ctx);
#ifdef _WIN32
        load_windows_root_store(t->ctx);
#endif
    }

    SSL_CTX_set_verify(t->ctx, SSL_VERIFY_PEER, NULL);

    t->ssl = SSL_new(t->ctx);
    if (!t->ssl) goto fail;

    X509_VERIFY_PARAM *param = SSL_get0_param(t->ssl);
    if (!param) goto fail;
    if (is_ip_literal(host)) {
        if (X509_VERIFY_PARAM_set1_ip_asc(param, host) != 1) goto fail;
    } else {
        if (SSL_set_tlsext_host_name(t->ssl, host) != 1) goto fail;
        if (X509_VERIFY_PARAM_set1_host(param, host, 0) != 1) goto fail;
    }

    t->rbio = BIO_new(BIO_s_mem());
    t->wbio = BIO_new(BIO_s_mem());
    if (!t->rbio || !t->wbio) {
        if (t->rbio) BIO_free(t->rbio);
        if (t->wbio) BIO_free(t->wbio);
        goto fail;
    }
    BIO_set_mem_eof_return(t->rbio, -1);
    BIO_set_mem_eof_return(t->wbio, -1);
    SSL_set_bio(t->ssl, t->rbio, t->wbio);
    SSL_set_connect_state(t->ssl);
    return t;

fail:
    if (t->ssl) SSL_free(t->ssl);
    if (t->ctx) SSL_CTX_free(t->ctx);
    free(t);
    return NULL;
}

/* Ephemeral self-signed TLS 1.2/1.3 server context (writes PEM cert to cert_pem_out for test CA pinning). */
B2BTls *b2b_tls_server_new_ephemeral(
    const char *cn,
    const char *san_ext,
    char *cert_pem_out,
    size_t cert_pem_cap
) {
    B2BTls *t = (B2BTls *)calloc(1, sizeof(B2BTls));
    if (!t) return NULL;
    t->ctx = SSL_CTX_new(TLS_server_method());
    if (!t->ctx) goto fail;
    if (SSL_CTX_set_min_proto_version(t->ctx, TLS1_2_VERSION) != 1) goto fail;

    EVP_PKEY *pkey = NULL;
    X509 *cert = NULL;
    if (generate_ephemeral_cert(cn ? cn : "localhost", san_ext ? san_ext : "DNS:localhost,IP:127.0.0.1", &pkey, &cert) != 0) {
        goto fail;
    }

    int ok = (SSL_CTX_use_certificate(t->ctx, cert) == 1) &&
             (SSL_CTX_use_PrivateKey(t->ctx, pkey) == 1) &&
             (SSL_CTX_check_private_key(t->ctx) == 1);

    if (ok && cert_pem_out && cert_pem_cap > 0) {
        BIO *pem_bio = BIO_new(BIO_s_mem());
        if (!pem_bio || PEM_write_bio_X509(pem_bio, cert) != 1) {
            if (pem_bio) BIO_free(pem_bio);
            ok = 0;
        } else {
            char *pem_ptr = NULL;
            long pem_len = BIO_get_mem_data(pem_bio, &pem_ptr);
            if (pem_len <= 0 || (size_t)pem_len + 1 > cert_pem_cap) {
                ok = 0;
            } else {
                memcpy(cert_pem_out, pem_ptr, (size_t)pem_len);
                cert_pem_out[pem_len] = '\0';
            }
            BIO_free(pem_bio);
        }
    }

    X509_free(cert);
    EVP_PKEY_free(pkey);
    if (!ok) goto fail;

    t->ssl = SSL_new(t->ctx);
    if (!t->ssl) goto fail;
    t->rbio = BIO_new(BIO_s_mem());
    t->wbio = BIO_new(BIO_s_mem());
    if (!t->rbio || !t->wbio) {
        if (t->rbio) BIO_free(t->rbio);
        if (t->wbio) BIO_free(t->wbio);
        goto fail;
    }
    BIO_set_mem_eof_return(t->rbio, -1);
    BIO_set_mem_eof_return(t->wbio, -1);
    SSL_set_bio(t->ssl, t->rbio, t->wbio);
    SSL_set_accept_state(t->ssl);
    return t;

fail:
    if (t->ssl) SSL_free(t->ssl);
    if (t->ctx) SSL_CTX_free(t->ctx);
    free(t);
    return NULL;
}

int b2b_tls_feed_net(B2BTls *t, const uint8_t *in, size_t in_len) {
    if (!t || !t->rbio || !in || in_len == 0 || in_len > (size_t)INT_MAX) return -1;
    int w = BIO_write(t->rbio, in, (int)in_len);
    return w > 0 ? w : -1;
}

int b2b_tls_drain_net(B2BTls *t, uint8_t *out, size_t out_cap, size_t *out_len) {
    if (!t || !t->wbio || !out_len) return -1;
    *out_len = 0;
    int pending = (int)BIO_ctrl_pending(t->wbio);
    if (pending <= 0) return 0;
    if (!out || out_cap == 0) return -1;
    int to_read = pending < (int)out_cap ? pending : (int)out_cap;
    int n = BIO_read(t->wbio, out, to_read);
    if (n > 0) {
        *out_len = (size_t)n;
        return 1;
    }
    return 0;
}

/* Returns 1 = handshake done, 0 = want read/write, -1 = error (including cert verify failure). */
int b2b_tls_handshake(B2BTls *t) {
    if (!t || !t->ssl) return -1;
    ERR_clear_error();
    int ret = SSL_do_handshake(t->ssl);
    if (ret == 1) return 1;
    int err = SSL_get_error(t->ssl, ret);
    if (err == SSL_ERROR_WANT_READ || err == SSL_ERROR_WANT_WRITE) return 0;
    return -1;
}

/* Returns >0 bytes written, 0 = want read/write, -1 = error. */
int b2b_tls_write_app(B2BTls *t, const uint8_t *buf, size_t len) {
    if (!t || !t->ssl || !buf || len == 0 || len > (size_t)INT_MAX) return -1;
    ERR_clear_error();
    int ret = SSL_write(t->ssl, buf, (int)len);
    if (ret > 0) return ret;
    int err = SSL_get_error(t->ssl, ret);
    if (err == SSL_ERROR_WANT_READ || err == SSL_ERROR_WANT_WRITE) return 0;
    return -1;
}

/* Returns >0 bytes read, 0 = want read/write, -2 = clean EOF, -1 = error. */
int b2b_tls_read_app(B2BTls *t, uint8_t *buf, size_t cap) {
    if (!t || !t->ssl || !buf || cap == 0 || cap > (size_t)INT_MAX) return -1;
    ERR_clear_error();
    int ret = SSL_read(t->ssl, buf, (int)cap);
    if (ret > 0) return ret;
    int err = SSL_get_error(t->ssl, ret);
    if (err == SSL_ERROR_WANT_READ || err == SSL_ERROR_WANT_WRITE) return 0;
    if (err == SSL_ERROR_ZERO_RETURN) return -2;
    return -1;
}

void b2b_tls_free(B2BTls *t) {
    if (!t) return;
    if (t->ssl) SSL_free(t->ssl);
    if (t->ctx) SSL_CTX_free(t->ctx);
    free(t);
}
