# B2B Connect — Technical Decisions (ADRs) & Technical Risk Register

> **Document License:** CC BY 4.0  
> **Phase:** Phase 1 — Research and Architecture

---

## Part 1: Architecture Decision Records (ADRs)

### ADR-001: Monorepo with Strict Crate Boundaries & License Separation
- **Decision:** Organize the repository as a Cargo workspace monorepo separating protocol specifications (`protocols/*`, MIT OR CC0-1.0), core Rust engines (`crates/*`, GPL-3.0-or-later), native virtual audio drivers (`drivers/*`, GPL-3.0-or-later; shared ABI header dual MIT / GPL-3.0-or-later), applications (`apps/*`, GPL-3.0-or-later), infrastructure (`infrastructure/*`), and documentation (`docs/*`, CC BY 4.0).
- **Rationale:** Satisfies Section 3.4 open-source licensing goals cleanly, lets third-party tools implement B2B Connect protocols under permissive terms without GPL propagation, and keeps real-time DSP isolated from UI and server code.

### ADR-002: Internal Audio Format — 48 kHz, 32-Bit Floating-Point, Interleaved Stereo
- **Decision:** Standardize internal audio processing on `48,000 Hz`, `f32`, 2-channel interleaved stereo.
- **Rationale:** Matches Opus's native 48 kHz clock (avoiding extra codec resampling), aligns with broadcast/OBS defaults, provides >1500 dB dynamic headroom during mixing without intermediate integer clipping, and simplifies SIMD vectorization.

### ADR-003: Opus (`libopus`) with Music-Tuned Profiles & No Voice DSP
- **Decision:** Use Xiph.org `libopus` (BSD-3-Clause) configured with `OPUS_APPLICATION_AUDIO`, `OPUS_SIGNAL_MUSIC`, stereo 48 kHz, in-band FEC, and real Opus PLC (`opus_decode_float` NULL packet recovery). Explicitly forbid AEC, AGC, and noise suppression.
- **Profiles:**
  - `Performance`: 160 kbps VBR, 20 ms frames (optional 10 ms), FEC on, complexity 8.
  - `HighQuality`: 320 kbps VBR, 20 ms frames, FEC on, complexity 10.
  - `UnstableConnection`: Adaptive 64–128 kbps, 20 ms frames, FEC on, expected packet loss dynamically fed from RTCP RR (5–20%), wider jitter buffer (60–140 ms).
- **Rationale:** Opus is the unmatched royalty-free open-source low-latency music codec. Dynamic loading (`dlopen` / `LoadLibrary`) with standard link fallback ensures zero build breakage across platforms.

### ADR-004: RFC-Compliant WebRTC Media & Control Core on OpenSSL 3
- **Decision:** Implement our core WebRTC transport (`crates/network-engine`) directly over Rust UDP/TCP sockets + OpenSSL 3 (`libssl`/`libcrypto` via a minimal audited C11 shim) covering RFC 5389/8489 STUN, RFC 8445 ICE, RFC 8656 TURN (coturn REST API), RFC 5764 DTLS-SRTP (`SRTP_AES128_CM_SHA1_80`), RFC 3711 SRTP/SRTCP with 64-packet replay window, RFC 3550 RTP/RTCP, RFC 7587 Opus RTP, and RFC 4566 SDP.
- **Alternatives Considered:** `libdatachannel` (MPL-2.0, requires heavy C++17 native dependency build matrix), `webrtc-rs` (MIT/Apache-2.0, large transitive crate tree), `str0m` (MIT/Apache-2.0, lacks built-in TURN/NIC I/O), Google `libwebrtc` (massive build footprint + voice-biased audio pipeline).
- **Rationale:** Gives complete deterministic control over audio packet scheduling, zero hidden voice-DSP processing, trivial cross-platform builds with standard OpenSSL 3, full compatibility with `coturn` and WebRTC wire semantics, and zero supply-chain bloat. The `MediaTransport` trait allows adding an optional browser-interop adapter (`webrtc-rs` / `str0m`) later if web participants are added.

### ADR-005: Native OS Audio Backends with Unified Rust Abstraction
- **Decision:** Abstract device enumeration, capture, and playback behind traits in `crates/audio-capture` and `crates/audio-playback` with native OS backends: WASAPI (shared + loopback) on Windows, Core Audio (`AUHAL` + macOS 14.2+ process taps) on macOS, and ALSA on Linux.
- **Rationale:** DJ hardware interfaces frequently exhibit exclusive-mode contention (ASIO/WASAPI exclusive) and multi-channel layouts (4–8+ outputs). Direct OS APIs expose exact error codes (`AUDCLNT_E_DEVICE_IN_USE`, sample-rate mismatches, default-device changes) needed for the guided Audio Setup Wizard.

### ADR-006: Dedicated Virtual Audio Devices ("B2B Master") via Shared-Memory Lock-Free Ring
- **Decision:**
  - **macOS:** Build a user-space Core Audio HAL `AudioServerPlugIn` (`drivers/macos/B2BMaster.driver`) with zero kernel extensions.
  - **Windows:** Build a minimal WDM/PortCls/WaveRT kernel audio driver (`drivers/windows/driver/B2BMaster.sys`) paired with a user-mode bridge (`drivers/windows/bridge`) so zero mixing/DSP enters kernel space.
  - **IPC Contract:** Share a single C11 lock-free SPSC ring buffer header (`drivers/shared/b2b_shm_ring.h`) between Rust (`crates/virtual-audio`) and both platform drivers, verified by automated C↔Rust ABI tests.
- **Rationale:** Satisfies Section 7 (Option B) cleanly: users select `B2B Master` directly in OBS without installing unrelated third-party virtual cable software, while keeping kernel code minimal and crash-safe.

### ADR-007: Fractional Windowed-Sinc Resampling for Hardware Clock Drift
- **Decision:** Implement a high-quality windowed-sinc polyphase resampler in `crates/audio-engine` supporting both integer/rational sample-rate conversion (44.1 / 48 / 88.2 / 96 kHz → 48 kHz) and micro-ratio drift tracking (`1.0 ± 0.0015`) driven by a PI controller on jitter-buffer fill.
- **Rationale:** Prevents periodic clicks/dropouts caused by oscillator drift between remote DJ computers during multi-hour B2B sessions.

### ADR-008: Multitrack Recording with Crash-Safe WAV + Optional Lossless FLAC
- **Decision:** Record three independent 48 kHz stereo streams (Track 1: DJ 1, Track 2: DJ 2, Track 3: Master) via dedicated non-RT disk writer threads fed by lock-free ring buffers. Default to 32-bit float / 24-bit PCM WAV with Broadcast Wave (`bext`) metadata and 1-second periodic header sync; support lossless FLAC via `libFLAC` (BSD-3-Clause). Pair every recording with `session_manifest.json` documenting estimated capture-to-mix latency offsets honestly.
- **Rationale:** Guarantees zero audio-thread stalls and preserves recordings even if the computer loses power mid-set.

### ADR-009: Account-Free Ephemeral Signaling Server with Hardened `coturn`
- **Decision:** Implement `apps/signaling-server` in Rust with zero mandatory database (in-memory TTL session store), RFC 6455 WebSocket + OpenSSL TLS (`wss://`), per-IP token-bucket rate limiting, CSPRNG room codes & bearer tokens, and `coturn` ephemeral HMAC-SHA1 credential generation. Pair with a hardened `coturn` config (`no-multicast-peers`, private IP `denied-peer-ip` blocks mitigating CVE-2020-26262, `no-tcp-relay`).
- **Rationale:** Zero PII collection, trivial one-command Docker self-hosting, and clean future path to optional PostgreSQL/auth when user accounts are added.

### ADR-010: Desktop Shell — Tauri 2 + React + TypeScript
- **Decision:** Use Tauri 2 (`apps/desktop/src-tauri`) with React + TypeScript (`apps/desktop/src`). High-rate metering (~30 Hz) streams via `tauri::ipc::Channel`; control actions use typed Tauri commands backed by atomic engine handles.
- **Rationale:** Small native binary size, low memory overhead compared to Electron (critical alongside CPU-heavy DJ software + OBS), and native Rust backend sharing workspace crates directly.

### ADR-011: Independent Optional WAN Sync Protocol + Modular DJ Adapters
- **Decision:** Build a custom WAN musical timeline & clock-offset protocol (`protocols/sync-protocol`, `crates/sync-engine`) independent of audio streaming, plus modular adapters (`crates/dj-integrations`) starting with Mixxx (MIDI/controller script), VirtualDJ (OS2L), Traktor (MIDI clock), Ableton Link (local-only bridge), and universal real-time audio BPM/onset analysis.
- **Rationale:** Ableton Link's multicast mDNS discovery is designed for LAN, not WAN; separating WAN sync from local adapters provides honest provenance tracking and never breaks audio when disabled.

### ADR-012: Zero-Dependency Core Workspace + Explicit External Build Targets
- **Decision:** Keep all 12 core crates, 3 protocol crates, signaling server, and headless B2B node free of external `crates.io` dependencies (using Rust `std` + audited native system libraries `libopus`, `OpenSSL 3`, `libFLAC`, `ALSA`/`WASAPI`/`CoreAudio`). Isolate Tauri/React (`apps/desktop`) and platform drivers (`drivers/macos`, `drivers/windows`) with their native toolchains and GitHub Actions CI matrix.
- **Rationale:** Ensures core audio, mixer, crypto/WebRTC, recording, virtual-audio IPC, and sync engines remain fast to compile, trivially auditable for licensing/security, and verifiable offline, while full desktop bundles and OS drivers build natively on Windows/macOS runners.

---

## Part 2: Technical Risk Register

| ID | Risk | Likelihood | Impact | Mitigation Strategy | Residual Status |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **R-01** | **Windows Secure Boot blocks unsigned `B2BMaster.sys` driver** | Certain without EV cert | High | Maintain minimal `SimpleAudioSample`-derived WDM/WaveRT driver; document EV cert + Microsoft Partner Center Attestation Signing workflow; provide guided fallback instructions; never bypass Windows security. | Open release gate (requires project EV cert + Partner Center account) |
| **R-02** | **macOS Gatekeeper / `coreaudiod` sandbox blocks HAL plugin or shm IPC** | Medium | High | Sign + notarize `.driver` and `.pkg` with Developer ID; configure `Info.plist` sandbox keys and dual-mode IPC (POSIX shm + internal loopback stream fallback); test across Intel & Apple Silicon macOS versions. | Requires macOS signing credentials & hardware QA |
| **R-03** | **DJ controller ASIO / WASAPI Exclusive Mode locks out audio capture** | High (Windows DJs) | High | Detect `AUDCLNT_E_DEVICE_IN_USE` explicitly in Audio Setup Wizard; guide DJs to enable shared output / PC Master Out (Rekordbox) / "Make Audio Available to Other Apps" (Serato) / loopback routing in plain language. | Mitigated via UX wizard + clear diagnostics |
| **R-04** | **Asymmetric Internet latency & Wi-Fi jitter causes audio dropouts** | High | High | Adaptive jitter buffer (20–140 ms), Opus in-band FEC + PLC, adaptive bitrate stepping, RTCP RR loss monitoring, prominent Ethernet recommendation & live network quality alerts. | Mitigated in `network-engine` + `audio-engine` |
| **R-05** | **Strict symmetric NAT / venue firewalls block P2P UDP** | Medium | High | Full RFC 8445 ICE + RFC 8656 TURN relay fallback over UDP/TCP/TLS (port 443) using self-hostable `coturn` with ephemeral HMAC-SHA1 credentials. | Mitigated |
| **R-06** | **Long-session oscillator clock drift causes buffer overrun/underrun** | Certain (>30 min) | Medium | PI-controlled fractional windowed-sinc resampler (`±0.15%` max rate nudge) continuously tracking remote jitter-buffer fill level. | Mitigated & unit-tested |
| **R-07** | **Master Mixer clipping during dual-DJ transitions (two hot -0 dBFS tracks summed)** | High | High | 32-bit float internal headroom, prominent red clip LEDs + peak hold meters, independent DJ gain faders (default -3 dB / 0 dB with headroom guidance), and opt-in transparent lookahead true-peak limiter (`-0.3 dBFS`). | Mitigated & unit-tested |
| **R-08** | **App crash or power loss corrupts multi-hour DJ recording** | Medium | High | Dedicated disk writer thread flushes RIFF/WAV header sizes every 1 second; FLAC/WAV writes never touch audio thread; session manifest saved incrementally. | Mitigated & tested |
| **R-09** | **DJ software lacks open BPM/beat API (e.g., Serato, Rekordbox)** | Certain | Medium | Make sync strictly optional; label provenance transparently (`DirectAppApi` / `LocalLinkBridge` / `AudioAnalysis` / `Unavailable`); ship real-time audio BPM/beat onset detector as universal fallback. | Mitigated |
| **R-10** | **Signaling / TURN server abuse (DoS or open relay amplification)** | Medium | High | Per-IP token-bucket rate limiting, max room/frame caps, short-lived `coturn` HMAC credentials, `denied-peer-ip` rules blocking loopback/private/link-local ranges, `no-multicast-peers`, `no-tcp-relay`. | Mitigated in server & `coturn` config |
| **R-11** | **Cross-platform hardware validation gap in Linux-only CI VM** | High (in VM) | Medium | Execute exhaustive automated unit/integration/ABI/network tests on Linux; provide GitHub Actions `windows-latest` & `macos-latest` build workflows plus structured physical hardware QA scripts for actual Windows+macOS DJ rigs. | Documented honestly in `DEVELOPMENT_STATUS.md` |
