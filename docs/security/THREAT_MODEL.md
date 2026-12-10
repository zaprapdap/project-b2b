# B2B Connect — Security Architecture & Operator Hardening Guide

> **License:** CC BY 4.0  
> See also root [SECURITY.md](../../SECURITY.md).

## 1. Cryptographic Controls Verified in Code
- **Media Confidentiality & Integrity:** OpenSSL 3 DTLS 1.2 (`DTLS1_2_VERSION` floor) negotiating `SRTP_AES128_CM_SHA1_80` (RFC 5764). Ephemeral ECDSA P-256 certificates are generated fresh per peer connection.
- **MITM Prevention:** Every peer verifies the remote X.509 certificate SHA-256 fingerprint against the SDP `a=fingerprint:sha-256` value in constant time (`constant_time_eq`) before exporting SRTP keys (`SSL_export_keying_material("EXTRACTOR-dtls_srtp")`). Tested in `crates/network-engine::transport::tests::rejects_mismatched_dtls_fingerprint_mitm_attack`.
- **Replay Protection:** RFC 3711 SRTP & SRTCP enforce a 64-packet sliding replay window and HMAC-SHA1-80 tag validation prior to decryption. Tested in `crates/network-engine::srtp::tests`.
- **Session Identifiers & Tokens:** Generated strictly via `OpenSSL RAND_bytes` (zero PII, zero sequential IDs).
- **DoS Protection:** Strict 64 KiB max WebSocket frame cap, max JSON nesting depth 32, per-IP token-bucket rate limiter, hard room count cap, and room TTL auto-reaping in `apps/signaling-server`.

## 2. Production Deployment Hardening Checklist
1. Always terminate TLS (`wss://`) via Caddy or Nginx in front of `b2b-signaling-server`.
2. Replace `CHANGE_ME_TO_STRONG_RANDOM_HEX_SECRET` in `infrastructure/coturn/turnserver.conf` and `.env` with `openssl rand -hex 32`.
3. Keep `denied-peer-ip`, `no-multicast-peers`, and `no-tcp-relay` enabled in `coturn` to prevent SSRF / internal VPC pivoting.
4. Never deploy `b2b-signaling-server` as root (both Dockerfile and systemd unit enforce non-privileged `b2b` user).
5. Sign macOS `.driver` + `.pkg` with Apple Developer ID + notarization, and Windows `B2BMaster.sys` with an EV certificate + Microsoft Partner Center Attestation Signing.
