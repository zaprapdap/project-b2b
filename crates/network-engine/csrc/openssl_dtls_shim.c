/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Minimal audited OpenSSL 3 C11 shim for DTLS 1.2 + use_srtp (RFC 5764),
 * AES-128-CTR, HMAC-SHA1, SHA-1/SHA-256, CSPRNG, and TLS/WSS streams. */

#include <stdint.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <openssl/bio.h>
#include <openssl/ec.h>
#include <openssl/err.h>
#include <openssl/evp.h>
#include <openssl/hmac.h>
#include <openssl/rand.h>
#include <openssl/srtp.h>
#include <openssl/ssl.h>
#include <openssl/x509.h>

int b2b_rand_bytes(uint8_t *buf, size_t len) {
    if (!buf && len > 0) return -1;
    return RAND_bytes(buf, (int)len) == 1 ? 0 : -1;
}

int b2b_sha1(const uint8_t *data, size_t len, uint8_t out[20]) {
    if (!out) return -1;
    unsigned int out_len = 0;
    return EVP_Digest(data, len, out, &out_len, EVP_sha1(), NULL) == 1 && out_len == 20 ? 0 : -1;
}

int b2b_sha256(const uint8_t *data, size_t len, uint8_t out[32]) {
    if (!out) return -1;
    unsigned int out_len = 0;
    return EVP_Digest(data, len, out, &out_len, EVP_sha256(), NULL) == 1 && out_len == 32 ? 0 : -1;
}

int b2b_md5(const uint8_t *data, size_t len, uint8_t out[16]) {
    if (!out) return -1;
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
    unsigned int out_len = 20;
    if (!HMAC(EVP_sha1(), key, (int)key_len, data, data_len, out, &out_len)) {
        return -1;
    }
    return out_len == 20 ? 0 : -1;
}

int b2b_aes_128_ctr(
    const uint8_t key[16],
    const uint8_t iv[16],
    const uint8_t *in,
    size_t len,
    uint8_t *out
) {
    EVP_CIPHER_CTX *ctx = EVP_CIPHER_CTX_new();
    if (!ctx) return -1;
    int ok = 0;
    int outl1 = 0;
    int outl2 = 0;
    if (EVP_EncryptInit_ex(ctx, EVP_aes_128_ctr(), NULL, key, iv) == 1 &&
        EVP_CIPHER_CTX_set_padding(ctx, 0) == 1 &&
        (len == 0 || EVP_EncryptUpdate(ctx, out, &outl1, in, (int)len) == 1) &&
        EVP_EncryptFinal_ex(ctx, out + outl1, &outl2) == 1) {
        ok = 1;
    }
    EVP_CIPHER_CTX_free(ctx);
    return ok ? 0 : -1;
}

/* Format an X.509 certificate SHA-256 fingerprint as uppercase "AA:BB:..." */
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

/* WebRTC peer certificates are self-signed and authenticated via SDP a=fingerprint pinning. */
static int dtls_verify_accept_self_signed(int preverify_ok, X509_STORE_CTX *ctx) {
    (void)preverify_ok;
    (void)ctx;
    return 1;
}

typedef struct B2BDtls {
    SSL_CTX *ctx;
    SSL *ssl;
    BIO *rbio;
    BIO *wbio;
    int is_server;
    int handshake_done;
} B2BDtls;

static int generate_ephemeral_cert(EVP_PKEY **pkey_out, X509 **cert_out) {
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
        name, "CN", MBSTRING_ASC, (const unsigned char *)"B2B-Connect-Peer", -1, -1, 0
    );
    X509_set_issuer_name(x509, name);

    if (X509_sign(x509, pkey, EVP_sha256()) == 0) {
        X509_free(x509);
        EVP_PKEY_free(pkey);
        return -1;
    }

    *pkey_out = pkey;
    *cert_out = x509;
    return 0;
}

B2BDtls *b2b_dtls_new(int is_server, char *fingerprint_out, size_t fp_cap) {
    B2BDtls *d = (B2BDtls *)calloc(1, sizeof(B2BDtls));
    if (!d) return NULL;
    d->is_server = is_server ? 1 : 0;

    d->ctx = SSL_CTX_new(is_server ? DTLS_server_method() : DTLS_client_method());
    if (!d->ctx) goto fail;

    if (SSL_CTX_set_min_proto_version(d->ctx, DTLS1_2_VERSION) != 1) goto fail;
    if (SSL_CTX_set_tlsext_use_srtp(d->ctx, "SRTP_AES128_CM_SHA1_80") != 0) goto fail;

    EVP_PKEY *pkey = NULL;
    X509 *cert = NULL;
    if (generate_ephemeral_cert(&pkey, &cert) != 0) goto fail;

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

    d->rbio = BIO_new(BIO_s_mem());
    d->wbio = BIO_new(BIO_s_mem());
    if (!d->rbio || !d->wbio) {
        if (d->rbio) BIO_free(d->rbio);
        if (d->wbio) BIO_free(d->wbio);
        goto fail;
    }
    BIO_set_mem_eof_return(d->rbio, -1);
    BIO_set_mem_eof_return(d->wbio, -1);
    SSL_set_bio(d->ssl, d->rbio, d->wbio);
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

static void drain_wbio(B2BDtls *d, uint8_t *out_pkt, size_t out_cap, size_t *out_len) {
    *out_len = 0;
    int pending = (int)BIO_ctrl_pending(d->wbio);
    if (pending > 0 && out_pkt && out_cap > 0) {
        int to_read = pending < (int)out_cap ? pending : (int)out_cap;
        int n = BIO_read(d->wbio, out_pkt, to_read);
        if (n > 0) {
            *out_len = (size_t)n;
        }
    }
}

/* Advance DTLS 1.2 handshake.
 * Returns: 1 = complete, 0 = in progress, -1 = fatal error. */
int b2b_dtls_step(
    B2BDtls *d,
    const uint8_t *in_pkt,
    size_t in_len,
    uint8_t *out_pkt,
    size_t out_cap,
    size_t *out_len
) {
    if (!d || !out_len) return -1;
    *out_len = 0;

    if (in_pkt && in_len > 0) {
        if (BIO_write(d->rbio, in_pkt, (int)in_len) <= 0) {
            return -1;
        }
    }

    if (d->handshake_done) {
        drain_wbio(d, out_pkt, out_cap, out_len);
        return 1;
    }

    int ret = SSL_do_handshake(d->ssl);
    drain_wbio(d, out_pkt, out_cap, out_len);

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

int b2b_dtls_peer_fingerprint(B2BDtls *d, char *fp_out, size_t fp_cap) {
    if (!d || !d->handshake_done) return -1;
    X509 *peer = SSL_get1_peer_certificate(d->ssl);
    if (!peer) return -1;
    int rc = format_cert_fingerprint(peer, fp_out, fp_cap);
    X509_free(peer);
    return rc;
}

/* Export 60 bytes of RFC 5764 SRTP keying material:
 * client_key(16) || server_key(16) || client_salt(14) || server_salt(14). */
int b2b_dtls_export_srtp_keys(B2BDtls *d, uint8_t out[60]) {
    if (!d || !d->handshake_done || !out) return -1;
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

/* Encrypt a sideband control/sync datagram over the established DTLS session. */
int b2b_dtls_send_app(
    B2BDtls *d,
    const uint8_t *plain,
    size_t plain_len,
    uint8_t *out_dgram,
    size_t out_cap,
    size_t *out_len
) {
    if (!d || !d->handshake_done || !out_len) return -1;
    *out_len = 0;
    int w = SSL_write(d->ssl, plain, (int)plain_len);
    if (w <= 0) return -1;
    drain_wbio(d, out_dgram, out_cap, out_len);
    return *out_len > 0 ? 0 : -1;
}

/* Decrypt an incoming DTLS datagram (control/sync payload or protocol retransmit). */
int b2b_dtls_recv_app(
    B2BDtls *d,
    const uint8_t *in_dgram,
    size_t in_len,
    uint8_t *plain_out,
    size_t plain_cap,
    size_t *plain_len,
    uint8_t *reply_out,
    size_t reply_cap,
    size_t *reply_len
) {
    if (!d || !d->handshake_done || !plain_len || !reply_len) return -1;
    *plain_len = 0;
    *reply_len = 0;
    if (in_dgram && in_len > 0) {
        if (BIO_write(d->rbio, in_dgram, (int)in_len) <= 0) return -1;
    }
    int r = SSL_read(d->ssl, plain_out, (int)plain_cap);
    drain_wbio(d, reply_out, reply_cap, reply_len);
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
