# B2B Connect — Development Roadmap

> **Document License:** CC BY 4.0  
> **Phase:** Phase 1 — Research and Architecture

## Overview

B2B Connect is developed incrementally across seven phases. The application must remain buildable and testable at the end of every phase.

```mermaid
flowchart LR
    P1["Phase 1\nResearch & Architecture"] --> P2["Phase 2\nAudio Proof of Concept"]
    P2 --> P3["Phase 3\nMaster Mixer & Recording"]
    P3 --> P4["Phase 4\nVirtual Audio Devices"]
    P4 --> P5["Phase 5\nDesktop Application"]
    P5 --> P6["Phase 6\nSync & DJ Adapters"]
    P6 --> P7["Phase 7\nBeta, Security & Release"]
```

---

## Phase 1 — Research & Architecture
**Deliverables:**
- `docs/architecture/TECHNICAL_FEASIBILITY.md`
- `docs/architecture/ARCHITECTURE.md`
- `docs/architecture/TECHNICAL_DECISIONS.md` (ADRs + Risk Register)
- `docs/architecture/DEVELOPMENT_ROADMAP.md`
- `THIRD_PARTY_LICENSES.md`, `docs/architecture/DEPENDENCY_INVENTORY.md`, `SBOM.spdx.json`
- `LICENSE` (GPL-3.0-or-later), `SECURITY.md`, `CONTRIBUTING.md`, `CHANGELOG.md`, `DEVELOPMENT_STATUS.md`
- Initial monorepo layout and root Cargo workspace

**Exit Criteria:** All architectural decisions documented, licenses audited for GPL-3.0-or-later compatibility, repository skeleton ready.

---

## Phase 2 — Audio Proof of Concept
**Deliverables:**
- `protocols/session-protocol`, `protocols/audio-protocol`
- `crates/audio-codec` (real `libopus` 48 kHz stereo music encoder/decoder + FEC + PLC + quality profiles)
- `crates/audio-engine` (lock-free SPSC ring buffers, windowed-sinc resampler + drift compensator, channel router, metering, adaptive jitter buffer)
- `crates/audio-capture`, `crates/audio-playback` (OS backend abstraction + ALSA/WASAPI/Core Audio bindings + device diagnostics)
- `crates/network-engine` (STUN/ICE/TURN, OpenSSL 3 DTLS-SRTP, SRTP/SRTCP with replay protection, RTP/RTCP, SDP, ICE restart, adaptive bitrate)
- `crates/session-manager` & `apps/signaling-server` (account-free rooms, CSPRNG codes/tokens, RFC 6455 WS/WSS, TURN credential minter, rate limiting)
- `apps/b2b-node` (working two-peer bidirectional encrypted Opus audio demonstration)
- Automated audio & networking tests (`tests/audio`, `tests/networking`)

**Exit Criteria:** Two independent peer processes connect via signaling server, negotiate DTLS-SRTP + ICE over real UDP sockets, exchange bidirectional 48 kHz stereo Opus audio, survive simulated packet loss/jitter/reconnect, and pass all automated tests.

---

## Phase 3 — Master Mixer & Multitrack Recording
**Deliverables:**
- `crates/audio-mixer` (32-bit float stereo mixer, DJ 1 & DJ 2 smoothed gain, mute, solo, L/R RMS/peak/clip meters, master gain, opt-in lookahead true-peak limiter)
- `crates/recording-engine` (non-blocking 3-track WAV + lossless FLAC recording via `libFLAC`, Broadcast Wave metadata, 1-second crash-safe header flush, timeline offset manifest JSON)
- Integration into `apps/b2b-node` (Host Master Mixer + independent monitor mix + 3-track recording)
- Automated mixer & recording verification tests

**Exit Criteria:** Independent verification of stereo channel ordering, gain accuracy, solo/mute logic, clipping prevention, limiter behavior, 3-track WAV/FLAC bit/signal integrity, and simulated crash recovery.

---

## Phase 4 — Virtual Audio Devices ("B2B Master")
**Deliverables:**
- `drivers/shared/b2b_shm_ring.h` (C11 lock-free shared-memory ring buffer ABI)
- `crates/virtual-audio` (Rust producer/consumer IPC + health/availability/recovery state machine + C↔Rust ABI test)
- `drivers/macos/` (Core Audio HAL `AudioServerPlugIn` `B2BMaster.driver`, CMake build, `Info.plist`, signing/notarization/install/uninstall/verify scripts)
- `drivers/windows/` (Minimal WDM/PortCls/WaveRT `B2BMaster.sys` driver source + INF + WDK project + user-mode bridge + install/uninstall/verify/attestation scripts)
- OBS integration verification guide & automated IPC stress/underrun/recovery tests

**Exit Criteria:** Shared-memory IPC verified end-to-end between Rust Master Mixer and compiled C consumer under underrun/overrun/restart conditions; macOS & Windows driver sources, build files, and installers complete and ready for OS-native compilation/signing/OBS testing.

---

## Phase 5 — Desktop Application (Tauri 2 + React + TypeScript)
**Deliverables:**
- `apps/desktop/src-tauri/` (Tauri 2 Rust shell integrating workspace crates, typed commands, high-frequency meter channel, decoupled audio runtime)
- `apps/desktop/src/` (React + TypeScript dark DJ-booth UI: Session, Audio + 6-step Setup Wizard, Master Mixer, Synchronization, Settings, live B2B Master livestream indicator, explicit recording controls)
- `apps/admin/` (lightweight self-hostable signaling server health/status dashboard)

**Exit Criteria:** Complete, real (zero mock/placeholder buttons) frontend + Tauri 2 backend wired to actual workspace commands, type-checked and ready for `tauri build` on Windows, macOS, and Linux.

---

## Phase 6 — Optional Synchronization Engine & DJ Software Integrations
**Deliverables:**
- `protocols/sync-protocol`
- `crates/sync-engine` (NTP-style WAN clock offset & delay estimator, shared musical timeline, Master/Follower/Off modes, tempo ramps, real-time audio BPM/beat onset detector)
- `crates/dj-integrations` (modular `DjAdapter` trait, Mixxx controller script + MIDI/bridge adapter, VirtualDJ OS2L TCP client, Traktor MIDI clock parser, Ableton Link local bridge interface, audio-analysis fallback)
- Automated sync convergence & adapter unit/integration tests

**Exit Criteria:** Optional sync cleanly decoupled from audio; clock offset & beat phase convergence verified under simulated WAN delay; provenance tags accurately reported.

---

## Phase 7 — Beta, Security, Infrastructure, Packaging & Release
**Deliverables:**
- `crates/telemetry` (privacy-preserving local diagnostics)
- `infrastructure/coturn/`, `infrastructure/deployment/`, `infrastructure/monitoring/` (hardened `coturn`, Docker Compose, systemd, Nginx/Caddy WSS, Prometheus/Grafana)
- `.github/workflows/ci.yml` & `release.yml` (cross-platform CI for Linux, Windows, macOS + Tauri bundling + driver builds)
- Complete user & developer documentation (`docs/user-guide/`, `docs/installation/`, `docs/development/`, `docs/security/`)
- Final end-to-end integration test suite (`tests/integration`, `tests/cross-platform`)
- Complete `SBOM.spdx.json`, `THIRD_PARTY_LICENSES.md`, `DEVELOPMENT_STATUS.md`, `CHANGELOG.md`, `README.md`

**Exit Criteria:** All local workspace builds and automated tests pass 100%; cross-platform CI workflows and physical hardware QA playbooks ready for Windows/macOS acceptance testing.
