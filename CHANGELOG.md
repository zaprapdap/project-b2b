# Changelog

All notable changes to **B2B Connect** are documented in this file.

## [0.1.0-alpha] — 2026-12-10

### Phase 1 — Research & Architecture
- Delivered `TECHNICAL_FEASIBILITY.md`, `ARCHITECTURE.md`, `TECHNICAL_DECISIONS.md` (ADR-001..012 + Technical Risk Register), `DEVELOPMENT_ROADMAP.md`, `LICENSE` (GPL-3.0-or-later), `THIRD_PARTY_LICENSES.md`, `DEPENDENCY_INVENTORY.md`, `SBOM.spdx.json`, `SECURITY.md`, and `CONTRIBUTING.md`.

### Phase 2 — Audio Proof of Concept
- Implemented `protocols/audio-protocol` and `protocols/session-protocol` (bounded RFC 8259 JSON).
- Implemented `crates/audio-codec` (real `libopus` stereo music encoder/decoder, dynamic bitrate, in-band FEC, Opus PLC).
- Implemented `crates/audio-engine` (wait-free SPSC ring buffers, 16-tap Blackman-Harris windowed-sinc resampler + PI clock-drift controller, multi-channel router, lock-free stereo metering, adaptive RFC 3550 jitter buffer).
- Implemented `crates/audio-capture` (ALSA, Core Audio, WASAPI backends + setup diagnostics) and `crates/audio-playback` (smoothed independent remote monitoring).
- Implemented `crates/network-engine` (OpenSSL 3 DTLS 1.2 `use_srtp` + SDP fingerprint verification, RFC 3711 SRTP/SRTCP + 64-packet replay protection, RFC 5389/8489 STUN, RFC 8445 ICE + restart, RFC 8656 TURN client + `coturn` REST minter, RFC 3550 RTP/RTCP, SDP, adaptive bitrate).
- Implemented `crates/session-manager` and `apps/signaling-server` (account-free WebSocket signaling, rate limiting, `/healthz`, `/metrics`).

### Phase 3 — Master Mixer & Multitrack Recording
- Implemented `crates/audio-mixer` (32-bit float stereo Master Mixer, per-DJ smoothed gain/mute/solo, L/R metering, clip detection, opt-in lookahead true-peak limiter).
- Implemented `crates/recording-engine` (non-blocking 3-track WAV + lossless `libFLAC` recording, Broadcast Wave `bext`, 1 s crash-safe header flush, timeline manifest JSON) and `tests/audio`.

### Phase 4 — Virtual Audio Devices ("B2B Master")
- Designed `drivers/shared/b2b_shm_ring.h` (C11/C++17 lock-free shared-memory ring ABI) and `crates/virtual-audio` with automated C11 ↔ Rust ABI & IPC tests.
- Implemented macOS Core Audio HAL `AudioServerPlugIn` (`drivers/macos/`) and Windows WDM/PortCls/WaveRT driver + user-mode bridge (`drivers/windows/`) with install/uninstall/verify/signing scripts.

### Phase 5 — Desktop Application
- Built `apps/desktop` (Tauri 2 Rust backend + React/TypeScript dark DJ-booth UI with Session, 6-step Audio Setup Wizard, Master Mixer, Synchronization, and Settings) and `apps/admin` signaling operator status dashboard.

### Phase 6 — Optional Synchronization & DJ Integrations
- Implemented `protocols/sync-protocol`, `crates/sync-engine` (NTP-style WAN clock offset filter, shared musical timeline, real-time audio BPM detector), `crates/dj-integrations` (Mixxx script + bridge, VirtualDJ OS2L, MIDI Clock, Ableton Link local bridge, honest compatibility matrix), `crates/telemetry`, `apps/b2b-node`, and full-stack `tests/integration`.

### Phase 7 — Infrastructure, Documentation & Release Automation
- Added production-hardened `infrastructure/coturn`, Docker Compose + Caddy WSS + systemd + Prometheus monitoring, cross-platform `.github/workflows/ci.yml`, User Guide, Installation/Self-Hosting Guide, Developer Guide, Security Hardening Guide, Cross-Platform Hardware Acceptance Plan, and `scripts/verify_all.sh`.
