# B2B Connect — Security Policy & Threat Model

> **Document License:** CC BY 4.0

## 1. Security & Privacy Commitments

B2B Connect is built with strict privacy and security boundaries from day one:

1. **Mandatory Media Encryption:** All audio and synchronization control packets transmitted over the Internet are encrypted via **DTLS 1.2 + SRTP (`SRTP_AES128_CM_SHA1_80`)** with ephemeral per-session ECDSA P-256 keys and mandatory SDP SHA-256 certificate fingerprint verification (`a=fingerprint`). Unencrypted remote media transmission is never permitted.
2. **Authenticated Signaling:** Production signaling runs over TLS (`wss://`). Room codes are generated from a CSPRNG (`OpenSSL RAND_bytes`) using an unambiguous 8-character alphabet (~40 bits entropy) with zero personally identifiable information (PII). Each participant additionally receives an opaque 256-bit random session token to authenticate signaling updates.
3. **Zero Hidden Audio Capture or Recording:**
   - B2B Connect captures audio **only** from the input/loopback device explicitly configured by the user.
   - Recording **never** starts automatically or silently; it requires explicit user activation and displays a persistent, high-contrast recording indicator in both the UI and logs.
4. **Zero Music Library Inspection:** B2B Connect never scans, indexes, hashes, or uploads local audio files, Rekordbox/Serato/Traktor/Mixxx databases, track playlists, or filenames.
5. **No Mandatory Cloud Accounts or Telemetry:** Sessions are account-free and ephemeral by default. All diagnostic logs stay local unless the user manually exports a bundle for troubleshooting.

---

## 2. Threat Model (STRIDE Analysis)

| Threat Category | Attack Scenario | Affected Component | Mitigation |
| :--- | :--- | :--- | :--- |
| **Spoofing / Room Hijacking** | Attacker guesses a room code or impersonates DJ 1 to inject audio or steal SDP offers. | `apps/signaling-server`, `crates/session-manager` | CSPRNG room codes (short TTL, single-use pair capacity), per-participant 256-bit bearer token, per-IP join rate limiting, optional room passphrase/lock once 2 DJs connect. |
| **Man-in-the-Middle (MITM)** | Rogue TURN server or compromised network intercepts UDP packets or substitutes DTLS certificates. | `crates/network-engine` | Mandatory DTLS-SRTP end-to-end encryption; TURN relays only opaque encrypted DTLS/SRTP datagrams; peer X.509 SHA-256 fingerprint verified strictly against SDP `a=fingerprint` delivered over `wss://`. |
| **Replay & Packet Injection** | Attacker captures SRTP/STUN/sync packets and replays them to glitch audio or desynchronize BPM. | `crates/network-engine`, `crates/sync-engine` | RFC 3711 SRTP 64-packet sliding replay window + HMAC-SHA1-80 authentication tag verification before Opus decode; STUN `MESSAGE-INTEGRITY` HMAC-SHA1 validation; sync messages transported inside authenticated encrypted control frames. |
| **Denial of Service (Signaling / Memory Exhaustion)** | Attacker floods WebSocket frames, huge JSON payloads, or creates thousands of ghost rooms. | `apps/signaling-server` | Token-bucket rate limiting per client IP, strict 64 KiB max WebSocket frame size, hard cap on active rooms and room TTL expiration, strict JSON parser depth & field validation. |
| **TURN Open Relay / SSRF Abuse (CVE-2020-26262 class)** | Attacker abuses `coturn` to scan internal VPC services or loopback endpoints. | `infrastructure/coturn` | Ephemeral HMAC-SHA1 REST credentials (`use-auth-secret`, 2-hour TTL), explicit `denied-peer-ip` rules for RFC 1918, loopback (`127.0.0.0/8`, `0.0.0.0`, `::1`), link-local (`169.254.0.0/16`, `fe80::/10`), CGNAT, `no-multicast-peers`, `no-tcp-relay`. |
| **Driver / Kernel Privilege Escalation** | Malicious local process crafts corrupt shared-memory indices to crash `coreaudiod` or Windows kernel driver. | `drivers/macos`, `drivers/windows`, `drivers/shared/b2b_shm_ring.h` | Drivers validate magic/version/power-of-two mask on every read, clamp frame counts (`min(avail, requested)`), never trust pointers inside shared memory, and zero-fill buffers on anomaly. Kernel driver performs zero DSP or dynamic allocation from user indices. |
| **Unauthorized OS Security Bypass** | Attempting to load unsigned drivers by disabling Secure Boot or SIP. | Installers & drivers | Strictly prohibited. Official releases use Apple Developer ID notarization (macOS) and Microsoft EV Partner Center Attestation Signing (Windows). |

---

## 3. Reporting a Vulnerability

Please **do not** open public GitHub issues for suspected security vulnerabilities.

1. Report privately via GitHub Security Advisories on the repository (or contact the maintainers directly).
2. Include reproduction steps, affected component/version, and potential impact.
3. We aim to acknowledge reports within 48 hours and publish coordinated advisories once a fix is verified.
