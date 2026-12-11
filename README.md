# B2B Connect

**Open-source remote B2B DJ collaboration platform — connect independent DJ booths over the Internet like plugging in a cable.**

B2B Connect lets two (and architecturally more) DJs in different locations perform together using their existing DJ software (**Algoriddim djay Pro**, Rekordbox, Serato DJ Pro, Traktor Pro, VirtualDJ, Mixxx, or any audio source), DJ controllers, audio interfaces, microphones, and headphones. It does **not** replace your DJ software — it bridges booths with encrypted stereo 48 kHz Opus audio, a dedicated 32-bit float **Master Mixer**, **DJ Booth Talkback & toggleable On-Air Mic**, seamless **OBS Studio** broadcast routing (**VB-Cable** on Windows, **BlackHole 2ch** on macOS, or OBS **Application Audio Capture**), simultaneous **3-track WAV/FLAC recording**, and optional **live Ableton Link WAN BPM synchronization**.

---

## Core Capabilities

- **Easy Drag-and-Drop Installers (Windows & macOS):** Ready-to-run Windows `.exe` installer and self-contained macOS `.dmg` installers for **both Apple Silicon and Intel** (all audio & TLS runtime libraries bundled inside `B2B Connect.app` — no Homebrew or terminal setup required).
- **Real-Time Audio Engine (`crates/audio-engine`, `crates/audio-codec`):** 48 kHz, 32-bit float stereo processing, wait-free SPSC ring buffers, 16-tap Blackman-Harris windowed-sinc resampler with PI clock-drift compensation, adaptive RFC 3550 jitter buffering, and Xiph.org `libopus` tuned specifically for music (`OPUS_APPLICATION_AUDIO` + `OPUS_SIGNAL_MUSIC`, in-band FEC, Opus PLC, zero destructive voice AEC/AGC/NS on DJ decks).
- **DJ Booth Talkback & Toggleable On-Air Mic (`crates/audio-engine`, `crates/audio-codec`, `crates/network-engine`, `apps/desktop`):** Dedicated mono 48 kHz Opus VoIP channel (`PT=112`) over the existing encrypted DTLS-SRTP tunnel, completely isolated from the stereo DJ music bus. Starts safely **Muted** and **Private (`Booth Intercom`)** so booth chatter never leaks to OBS or recordings. Supports tactile **Hold to Talk** (with `` ` `` Backquote hotkey), **Open Mic** with 80 Hz HPF + 3-preset noise gate, **ON AIR → Broadcast** with smooth `-6 dB` music auto-ducking, Host partner safety gate (**Partner Mic: Booth Only** default), and a persistent 1-click red Top Bar **`● ON AIR`** panic-mute button.
- **Encrypted WebRTC-Compatible Media Transport (`crates/network-engine`):** OpenSSL 3 DTLS 1.2 + `use_srtp` (RFC 5764) with mandatory SDP SHA-256 certificate fingerprint verification, RFC 3711 per-SSRC SRTP/SRTCP with 64-packet replay protection, RFC 5389/8489 STUN, RFC 8445 ICE + ICE restart, RFC 8656 TURN relay fallback (`coturn` REST HMAC-SHA1 compatible), RTCP RTT/loss telemetry, and adaptive bitrate.
- **32-Bit Float Master Mixer & 3-Mode Booth Monitoring (`crates/audio-mixer`, `crates/audio-playback`):** Per-DJ smoothed faders, mute, solo, stereo RMS/peak/clip meters, master bus, and opt-in lookahead brickwall true-peak limiter (`-0.3 dBFS`). Local Booth Monitoring switches cleanly between **Partner Only** (zero-echo club mode), **Master Mix** (audition the exact OBS mix, including solo soundchecks), and **Custom Mix** (independent partner + local booth levels) with an automatic **Feedback-Loop Guard**.
- **OBS Studio Master Broadcast Output (`crates/audio-playback`, `apps/desktop`):** Dedicated stereo **OBS & Stream Output** auto-detects free **VB-Cable** (`CABLE Input` -> OBS `CABLE Output`) on Windows or free **BlackHole 2ch** on macOS (both optional external downloads, never bundled), or works with zero extra installs via any spare playback output or OBS Studio **Application Audio Capture** — complete with a built-in `-12 dBFS` 2-second L/R **`Test OBS Feed`** pulse.
- **Multitrack Recording (`crates/recording-engine`):** Non-blocking 3-stream recording (Track 1: DJ 1 music stem, Track 2: DJ 2 music stem, Track 3: Combined Master including On-Air mic) in crash-recoverable WAV (32-bit float / 24-bit PCM + Broadcast Wave metadata) or lossless 24-bit FLAC (`libFLAC`), paired with `session_manifest.json`.
- **Optional Live Ableton Link WAN Sync & DJ Adapters (`crates/sync-engine`, `crates/dj-integrations`):** Independent of audio transport; embedded **Ableton Link 4.1.1** (`GPL-2.0-or-later`) local-to-WAN bridge with strict one-way Tempo Lead authority, 1-click Tempo Lead handoff, Fluid Beatgrid dampening, `Sync BPM Only` (default) vs `Sync BPM + Beat Phase`, solo idle soundcheck, plus first-class **Algoriddim djay Pro**, Rekordbox, Serato, Traktor, VirtualDJ OS2L, and Mixxx controller script support.
- **Desktop Application (`apps/desktop`):** Tauri 2 + React + TypeScript dark DJ-booth UI with Session, 6-step Audio Setup Wizard (with OS-aware DJ app guides), Master Mixer + Booth Monitor + Booth Talkback Mic, Live Link Synchronization, and locally remembered Settings.
- **100% Free, Open-Source & Self-Hostable (`apps/signaling-server`, `infrastructure/`):** Account-free ephemeral WebSocket signaling server + hardened `coturn` + Caddy WSS + Prometheus stack via `docker compose up`.

---

## Quick Verification (Linux / macOS / Windows with Rust + C++17 + OpenSSL 3 + libopus)

```bash
git submodule update --init --recursive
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