# Changelog

All notable changes to **B2B Connect** are documented in this file.

## [0.3.0] — 2026-12-10

### Zero-Driver Windows Master Broadcast Output & 3-Mode Local Booth Monitoring
- **Retired Unsigned Windows Kernel Driver (`B2BMaster.sys`) — 100% Secure Boot Safe:** Removed the custom unsigned Windows `.sys` kernel driver requirement and NSIS driver hooks (`apps/desktop/src-tauri/tauri.windows.conf.json`, `driver_installer.rs`, `.github/workflows/ci.yml`, `.github/workflows/release.yml`, `drivers/windows/README.md`) while keeping macOS's user-space `B2BMaster.driver` Core Audio HAL plug-in intact.
- **Dedicated Master Broadcast Output (WASAPI / Core Audio / ALSA) (`crates/audio-playback`, `apps/desktop`):** Added an independent lock-free `BroadcastStreamHandle` audio thread that sends the combined 48 kHz stereo Master Mix to any OS playback device—auto-detecting free, Microsoft-signed **VB-Cable** (`CABLE Input`) or **VoiceMeeter** (never bundled, 100% `GPL-3.0-or-later` clean) with a guided download link + 1-click **Refresh & Auto-Detect**, or working with zero extra installs via any spare playback output or OBS Studio **Application Audio Capture**.
- **3-Mode Local Booth Monitoring (`Partner Only` / `Master Mix` / `Custom Mix`) (`crates/audio-playback`, `apps/desktop`):** Upgraded `MonitorControls` + `PlaybackStreamHandle::spawn_booth_monitor` with click-free 5 ms smoothed mode switching and independent partner/local/master levels (persisted locally), shared across both the **Master Mixer** and **Audio Wizard Step 2** (`BoothMonitorCard.tsx`). Enables instant solo soundchecks and auditioning the exact post-fader/post-limiter Master Mix without altering OBS or 3-track recording.
- **Automatic Feedback-Loop Protection & Studio-Safe OBS Check Pulse:** Added real-time loopback endpoint matching (`is_loopback_feedback_conflict`) that hard-mutes local/master monitoring and broadcast output whenever a `[WASAPI Loopback]` capture targets the same playback device, plus a studio-safe `-12 dBFS` 2-second Left -> Right **`Test OBS Feed`** check pulse (interlocked off during live sessions), dynamic device-aware Step 6 OBS checklists, clickable top-bar Monitor/Broadcast pills, and automatic GitHub Release asset attachment in `release.yml`.

## [0.2.0] — 2026-12-10

### Live Ableton Link WAN BPM Sync & First-Class Algoriddim djay Pro Support
- **Embedded Native Ableton Link 4.1.1 Engine (`third_party/ableton-link`, `crates/dj-integrations`):** Integrated the official `Ableton/link` `Link-4.1.1` C++17 SDK (`GPL-2.0-or-later`) + `asio-standalone` (`BSL-1.0`) via an exception-safe cross-platform C ABI shim (`b2b_ableton_link_shim.cpp`) compiled cleanly on Linux, macOS, and Windows MSVC, running on a dedicated off-audio 20 Hz background thread with zero real-time audio/mixer coupling.
- **Anti-Ping-Pong WAN Sync Bridge & Fluid Beatgrid Stabilization (`protocols/sync-protocol`, `crates/sync-engine`, `apps/b2b-node`):** Added `SyncMode::BpmOnly` (default, works at any Internet latency) and opt-in `SyncMode::BpmAndBeatPhase`, strict one-way `Tempo Lead -> Follow Partner` WAN authority, `±0.03 BPM` Fluid Beatgrid micro-jitter dampening with immediate pitch-ramp tracking, `±0.02 BPM` local echo suppression, gentle manual pitch-fader override pause with `[Re-Lock to Partner]` / `[Take Tempo Lead]`, and 1-click WAN `RoleHandoff` (`Take Tempo Lead` / `Pass Lead ->`).
- **First-Class Algoriddim djay Pro Support (macOS & Windows):** Added `DjSoftwareKind::DjayPro` ("Algoriddim djay Pro") to the honest DJ capability matrix (`crates/dj-integrations`), OS-aware Audio Setup Wizard routing pills (including the critical `Split Output OFF` stereo/no-cue-bleed guide), 3-step Ableton Link + Deck `SYNC` ON booth checklists, and `USER_GUIDE.md` documentation.
- **Booth-First Desktop UI & Remembered Local Preferences (`apps/desktop`):** Redesigned `SyncPanel.tsx` (1-toggle Ableton Link Bridge, live `"N local Link app(s) connected"` badge, Solo Local Link Soundcheck while idle, Dynamic Latency Coach, Beat-1 downbeat visualizer + phase sweep bar, collapsible full compatibility matrix), upgraded `AudioWizard.tsx` + persistent top-bar `LINK • BPM • LEAD/FOLLOW` pill, added macOS 15+ `NSLocalNetworkUsageDescription` to `Info.plist`, and added atomic local-only JSON preferences persistence (signaling URL, DJ name, preferred DJ app, audio devices, recording folder, and sync settings).

## [0.1.0-alpha] — 2026-12-10

### Sprint 1 & Sprint 2 Hardening, Live OS Audio & Cross-Platform CI
- **CI & Release Packaging:** Consolidated macOS GitHub Actions into a single universal `macos-15` job (fixing PR #1 macOS runner timeouts), added tagged `.github/workflows/release.yml`, generated valid macOS `icon.icns`, added `Info.plist` + Hardened Runtime `entitlements.plist`, hardened `Dockerfile.signaling`, and fixed SPDX relationship direction in `SBOM.spdx.json`.
- **Network & Signaling Security:** Implemented real OpenSSL TLS 1.2/1.3 `wss://` signaling client + stateful timeout-safe `WsReader`; enforced strict signaling relay sender/session auth, zero mutex holds across TCP writes, connection caps, bounded rate limiting, trusted proxy `X-Forwarded-For`, and monotonic connection IDs; bound `0.0.0.0:0` WAN ICE transport with STUN/TURN gathering, DTLS datagram-queue BIO + timeout retransmissions, MITM abort + pre-ICE gating, TURN refresh, and authenticated 5 s RX liveness recovery.
- **Audio DSP, SHM ABI & Recorder:** Fixed limiter cumulative GR & clickless shadow-primed crossfade, NaN sanitization, monotonic RFC 3550 `u16` jitter-buffer wraparound, PI clock-drift ASRC, and dynamic quality profile switching; hardened `drivers/shared/b2b_shm_ring.h` (64-byte alignment, UB-free `AtomicU32` samples, 2 s stale heartbeat, OS-safe `O_NOFOLLOW` paths, native OBS detection); added automatic >4 GiB RF64 WAV upgrade, lockstep 3-track ring pushes, real UTC BWF timestamps, `~/Music/B2B Connect Recordings` default, and `libFLAC` error checking.
- **Live OS Audio & Virtual Drivers:** Implemented native Linux ALSA, macOS Core Audio AUHAL, and Windows WASAPI capture/playback backends with automatic reconnect and local passthrough monitoring; hardened macOS HAL plugin (dynamic SHM watcher, sleep/wake clock re-anchoring, portable CTest suite) and completed Windows PortCls/WaveRT miniport/topology/power driver + unified SHM user-mode bridge.
- **Desktop App Integration:** Fixed Tauri 2 camelCase mixer/limiter IPC keys, wired live OS capture/playback & monotonic `Instant` pacing into the background audio loop, made session/recording Tauri commands async & cancellable without blocking UI or audio locks, shared single-owner `VirtualMasterProducer` and lock-free `Arc` controls across idle/active sessions, added zero-syscall background-probed snapshots, and wired live `AudioBpmDetector` Master fallback.
- **1-Click Windows Driver `.exe` & All-in-One Installer:** Built zero-dependency native Win32 `B2BMaster-Driver-Setup.exe` (`drivers/windows/installer/b2b_driver_setup.c` + UAC `requireAdministrator` manifest) using SetupAPI/NewDev (`SetupDiCreateDeviceInfoW` + `UpdateDriverForPlugAndPlayDevicesW` with rollback, `CM_Get_DevNode_Status` verification, interactive Install/Repair/Uninstall dialogs, and silent CLI flags); added `apps/desktop/src-tauri/tauri.windows.conf.json` + `nsis/hooks.nsh` so the Tauri 2 Windows `.exe` installer automatically manages `B2B Master` and bundles runtime DLLs; added in-app 1-click Install/Repair/Uninstall buttons in Audio Setup Wizard Step 5 & Settings plus non-elevated Windows user-token `b2b_win_bridge.exe` auto-launching.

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
