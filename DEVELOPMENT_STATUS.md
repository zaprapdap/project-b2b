# B2B Connect — Persistent Development Status

**Last Updated:** 2026-12-10  
**Current Phase:** **v0.3.0** — Zero-Driver Windows Master Broadcast Output, 3-Mode Local Booth Monitoring, Automatic Feedback-Loop Guard & OBS L/R Check Pulse (`feat/v0.3.0-broadcast-output-booth-monitor`)  
**Build Environment:** Ubuntu 24.04 x86_64 (`rustc 1.100.0`, `cargo 1.100.0`, `gcc/g++ 13.3`, `clang 18.1`, `node 22.23.5`, `libopus 1.4`, `OpenSSL 3.0.13`, `libFLAC 1.4.3`, `libasound 1.2.11`, `Ableton Link 4.1.1`)

---

## Completed Work
- [x] **v0.1.0 Foundation & Public Launch Infrastructure (Merged via PR #1):** Full Rust audio/WebRTC/mixer/recorder/virtual-audio workspace, universal macOS `.dmg` + `B2BMaster.driver`, Windows Tauri 2 NSIS `.exe` installer, and verified live self-hosted `wss://` signaling deployment.
- [x] **v0.2.0 — Live Native Ableton Link 4.1.1 WAN Sync & Algoriddim djay Pro Support (Merged via PR #2, Released as `v0.2.0`):** Embedded official `Ableton/link` `Link-4.1.1` C++17 SDK, anti-ping-pong `Tempo Lead -> Follow Partner` WAN sync bridge, Fluid Beatgrid dampening, 1-click Tempo Lead handoff, first-class Algoriddim djay Pro setup guides, and atomic local-only JSON preferences persistence.
- [x] **v0.3.0 — Zero-Driver Windows Master Broadcast Output (`crates/audio-playback`, `apps/desktop`, `.github/workflows/`):**
  - Retired the unsigned custom Windows `B2BMaster.sys` kernel driver requirement (`drivers/windows/README.md`, `tauri.windows.conf.json`, `driver_installer.rs`, `ci.yml`, `release.yml`) so Windows 10/11 DJs keep Secure Boot ON with zero `testsigning` prompts, while preserving macOS's user-space `B2BMaster.driver` Core Audio HAL plug-in.
  - Added independent lock-free `BroadcastStreamHandle` audio thread (`crates/audio-playback`) routing the combined 48 kHz stereo Master Mix to any OS playback device—with automatic signed virtual-cable detection (**VB-Cable** `CABLE Input` / **VoiceMeeter** / **BlackHole**, never bundled), guided allowlisted VB-Cable download link, 1-click **Refresh & Auto-Detect**, and zero-extra-install OBS paths (`Audio Output Capture` / `Application Audio Capture`).
  - Added automatic GitHub Release asset attachment (`gh release upload`) in `.github/workflows/release.yml`.
- [x] **v0.3.0 — 3-Mode Local Booth Monitoring, Feedback-Loop Guard & OBS Test Pulse (`crates/audio-playback`, `crates/audio-mixer`, `apps/desktop`):**
  - Upgraded `MonitorControls` + `PlaybackStreamHandle::spawn_booth_monitor` with single lockstep `BoothFrame` ring (zero inter-stream phase drift), ~45 ms -> ~20 ms high-water clock-drift trim, click-free 5 ms smoothed **`Partner Only`** / **`Master Mix`** / **`Custom Mix`** switching, lock-free UI slider updates with debounced background preference persistence, shared across `MasterMixerPanel.tsx` and `AudioWizard.tsx` Step 2 via `BoothMonitorCard.tsx`.
  - Added off-audio `b2b-device-manager` and `b2b-device-reaper` worker threads so OS device open/join never blocks `b2b-desktop-engine-loop`, and comprehensive feedback-loop detection (`is_audio_feedback_conflict` covering WASAPI loopback, `wasapi:default-loopback`, paired VB-Cable/VoiceMeeter Input↔Output, duplex BlackHole UIDs, and `B2B Master` self-capture) with generation-gated post-reap guard disarming.
  - Added studio-safe `-12 dBFS` 2-second Left -> Right **`Test OBS Feed`** check pulse via single-pass `MasterMixer::process_block_with_overlay` (refuses while live, feedback-guarded, or unrouted) and clickable top-bar Broadcast & Monitor status pills.

## Working Features (Verified by Automated Tests in Linux VM)
- `b2b-audio-playback` & `b2b-audio-mixer` unit tests (13/13 passed) verifying lockstep `BoothFrame` 3-mode Booth Monitor, high-water clock-drift trim, hard-mute Feedback-Loop Guard, independent `BroadcastStreamHandle` 44.1 kHz resampling + disconnect health flipping, safe VB-Cable/VoiceMeeter auto-detection priority, comprehensive loopback + virtual-cable conflict detection, single-pass `process_block_with_overlay`, and `-12 dBFS` L -> R stereo OBS test pulse (`crates/audio-playback/src/{lib.rs,broadcast.rs}`, `crates/audio-mixer/src/lib.rs`).
- Real two-instance native **Ableton Link 4.1.1** local UDP multicast discovery, bidirectional BPM lock, anti-ping-pong WAN sync, Fluid Beatgrid dampening, and 1-click WAN `RoleHandoff` (`crates/dj-integrations`, `crates/sync-engine`, `tests/integration`).
- Real TLS 1.2/1.3 `wss://` signaling client + server, WAN ICE/STUN/TURN + OpenSSL 3 DTLS 1.2 `use_srtp` + RFC 3711 SRTP/SRTCP + SDP fingerprint verification, `libopus` music codec, 32-bit float Master Mixer, 3-track WAV/RF64 & `libFLAC` recorder, and C11 ↔ Rust shared-memory ABI parity (`crates/virtual-audio` + `drivers/macos/tests/test_macos_shm_contract.c`).

## Known Bugs
- None open in automated test suites.

## Technical Blockers & Remaining Hardware/Release Gates (Reported Honestly)
1. **Desktop App Tauri 2 / npm Build Requires Internet Access:** This offline Linux VM cannot reach `crates.io` or `registry.npmjs.org`; `apps/desktop` (`npm install && npm run build && cargo check`) is validated in GitHub Actions (`.github/workflows/ci.yml`) across `ubuntu-latest`, `windows-latest`, and `macos-15`.
2. **Physical DJ Software, VB-Cable & OBS Studio Hardware QA:** Automated tests verify all DSP, mixing, broadcast playback, feedback-loop guard, and test-pulse invariants, but live verification on physical Windows 10/11 & macOS DJ booths (with Algoriddim djay Pro, VB-Cable, headphones, controllers, and OBS Studio) requires real user hardware.
3. **macOS Code Signing / Notarization:** `B2BMaster.driver` works in user space on macOS without a kernel extension; public Gatekeeper-free distribution still benefits from an Apple Developer ID certificate if desired later. Windows no longer needs any kernel driver signing certificate at all!

## Test Results
- `./scripts/verify_all.sh` — **ALL PASSED** (0 warnings, all workspace unit & integration tests + release binaries + `b2b-node` smoke check).
- `gcc -std=c11 -Wall -Wextra -Werror -I drivers/shared drivers/macos/tests/test_macos_shm_contract.c` — **ALL PASSED**.
- Independent adversarial `code-reviewer` audit completed (all 13 findings remediated prior to PR #3).

## Next Actions
1. Push `feat/v0.3.0-broadcast-output-booth-monitor`, open PR #3, and verify 100% green CI across `linux-full`, `windows-full`, and `macos-full`.
2. Once approved & merged, tag and release `v0.3.0` (with installers automatically built and attached to the GitHub Release page via `.github/workflows/release.yml`).
3. Perform real-hardware Windows 10/11 + VB-Cable + OBS Studio & Booth Monitor smoke test using the `v0.3.0` installer.
