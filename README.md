# B2B Connect

**Open-source remote B2B DJ collaboration platform — connect independent DJ booths over the Internet like plugging in a cable.**

B2B Connect lets two (and architecturally more) DJs in different locations perform together using their existing DJ software (Rekordbox, Serato DJ Pro, Traktor Pro, VirtualDJ, Mixxx, or any audio source), DJ controllers, audio interfaces, and headphones. It does **not** replace your DJ software — it bridges booths with encrypted stereo 48 kHz Opus audio, a dedicated 32-bit float **Master Mixer**, a native **`B2B Master`** virtual audio device for **OBS Studio**, simultaneous **3-track WAV/FLAC recording**, and optional **WAN tempo/beat synchronization**.

---

## Core Capabilities

- **Real-Time Audio Engine (`crates/audio-engine`, `crates/audio-codec`):** 48 kHz, 32-bit float stereo processing, wait-free SPSC ring buffers, 16-tap Blackman-Harris windowed-sinc resampler with PI clock-drift compensation, adaptive RFC 3550 jitter buffering, and Xiph.org `libopus` tuned specifically for music (`OPUS_APPLICATION_AUDIO` + `OPUS_SIGNAL_MUSIC`, in-band FEC, Opus PLC, zero destructive voice AEC/AGC/NS).
- **Encrypted WebRTC-Compatible Media Transport (`crates/network-engine`):** OpenSSL 3 DTLS 1.2 + `use_srtp` (RFC 5764) with mandatory SDP SHA-256 certificate fingerprint verification, RFC 3711 SRTP/SRTCP with 64-packet replay protection, RFC 5389/8489 STUN, RFC 8445 ICE + ICE restart, RFC 8656 TURN relay fallback (`coturn` REST HMAC-SHA1 compatible), RTCP RTT/loss telemetry, and adaptive bitrate.
- **32-Bit Float Master Mixer (`crates/audio-mixer`):** Per-DJ smoothed faders, mute, solo, stereo RMS/peak/clip meters, master bus, and opt-in lookahead brickwall true-peak limiter (`-0.3 dBFS`). Zero boomerang routing of the host's local audio.
- **`B2B Master` Virtual Audio Device (`crates/virtual-audio`, `drivers/macos`, `drivers/windows`):** Shared-memory lock-free C11/Rust ring buffer (`drivers/shared/b2b_shm_ring.h`) feeding a native macOS Core Audio HAL `AudioServerPlugIn` (`B2BMaster.driver`) and Windows minimal WDM/PortCls/WaveRT driver (`B2BMaster.sys`) + bridge so OBS Studio selects **`B2B Master`** directly without third-party virtual cables.
- **Multitrack Recording (`crates/recording-engine`):** Non-blocking 3-stream recording (Track 1: DJ 1, Track 2: DJ 2, Track 3: Combined Master) in crash-recoverable WAV (32-bit float / 24-bit PCM + Broadcast Wave metadata) or lossless 24-bit FLAC (`libFLAC`), paired with `session_manifest.json`.
- **Optional Synchronization & DJ Adapters (`crates/sync-engine`, `crates/dj-integrations`):** Independent of audio transport; NTP-style WAN clock-offset estimation, Master/Follower/Off musical timeline, real-time audio BPM detector, plus Mixxx controller script, VirtualDJ OS2L, Traktor MIDI Clock, and local Ableton Link bridge with honest provenance badges.
- **Desktop Application (`apps/desktop`):** Tauri 2 + React + TypeScript dark DJ-booth UI with Session, 6-step Audio Setup Wizard, Master Mixer, Synchronization, and Settings.
- **100% Free, Open-Source & Self-Hostable (`apps/signaling-server`, `infrastructure/`):** Account-free ephemeral WebSocket signaling server + hardened `coturn` + Caddy WSS + Prometheus stack via `docker compose up`.

---

## Quick Verification (Linux / macOS / Windows with Rust + OpenSSL 3 + libopus)

```bash
./scripts/verify_all.sh
```

## Documentation

- **DJ User Guide & OBS Setup:** [docs/user-guide/USER_GUIDE.md](docs/user-guide/USER_GUIDE.md)
- **Installation, Drivers & Self-Hosting:** [docs/installation/INSTALLATION.md](docs/installation/INSTALLATION.md)
- **System Architecture:** [docs/architecture/ARCHITECTURE.md](docs/architecture/ARCHITECTURE.md)
- **Technical Feasibility Report:** [docs/architecture/TECHNICAL_FEASIBILITY.md](docs/architecture/TECHNICAL_FEASIBILITY.md)
- **Architecture Decisions & Risk Register:** [docs/architecture/TECHNICAL_DECISIONS.md](docs/architecture/TECHNICAL_DECISIONS.md)
- **Developer Guide:** [docs/development/DEVELOPER_GUIDE.md](docs/development/DEVELOPER_GUIDE.md)
- **Security Policy & Threat Model:** [SECURITY.md](SECURITY.md) & [docs/security/THREAT_MODEL.md](docs/security/THREAT_MODEL.md)
- **Cross-Platform Acceptance Plan:** [tests/cross-platform/ACCEPTANCE_TEST_PLAN.md](tests/cross-platform/ACCEPTANCE_TEST_PLAN.md)
- **Persistent Engineering Status:** [DEVELOPMENT_STATUS.md](DEVELOPMENT_STATUS.md)

## Licensing

- **Desktop App, Engines, Drivers, Signaling Server:** GNU General Public License v3.0 or later ([LICENSE](LICENSE))
- **Wire Protocols (`protocols/*`):** Dual-licensed `MIT OR CC0-1.0`
- **Documentation (`docs/*`):** `CC BY 4.0`
- **Third-Party Audit & SBOM:** [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md) & [SBOM.spdx.json](SBOM.spdx.json)