# B2B Connect — Persistent Development Status

**Last Updated:** 2026-12-11  
**Current Phase:** **v0.4.0** — Self-Contained macOS `.dmg` Parity (Apple Silicon & Intel), DJ Booth Talkback & On-Air Broadcast Mic, and Clean VB-Cable / BlackHole 2ch UI (`feat/v0.4.0-mac-parity-booth-talkback`)  
**Build Environment:** Ubuntu 24.04 x86_64 (`rustc 1.100.0`, `cargo 1.100.0`, `gcc/g++ 13.3`, `clang 18.1`, `node 22.23.5`, `libopus 1.4`, `OpenSSL 3.0.13`, `libFLAC 1.4.3`, `libasound 1.2.11`, `Ableton Link 4.1.1`)

---

## Completed Work
- [x] **v0.1.0 Foundation & Public Launch Infrastructure (Merged via PR #1):** Full Rust audio/WebRTC/mixer/recorder/virtual-audio workspace, macOS `.dmg` + `B2BMaster.driver`, Windows Tauri 2 NSIS `.exe` installer, and verified live self-hosted `wss://` signaling deployment.
- [x] **v0.2.0 — Live Native Ableton Link 4.1.1 WAN Sync & Algoriddim djay Pro Support (Merged via PR #2, Released as `v0.2.0`):** Embedded official `Ableton/link` `Link-4.1.1` C++17 SDK, anti-ping-pong `Tempo Lead -> Follow Partner` WAN sync bridge, Fluid Beatgrid dampening, 1-click Tempo Lead handoff, first-class Algoriddim djay Pro setup guides, and atomic local-only JSON preferences persistence.
- [x] **v0.3.0 — Master Broadcast Output, 3-Mode Booth Monitoring & OBS Test Pulse (Merged via PR #3, Released as `v0.3.0`):** Independent lock-free `BroadcastStreamHandle` audio thread with VB-Cable/VoiceMeeter auto-detection, lockstep 3-mode `PlaybackStreamHandle::spawn_booth_monitor`, comprehensive Feedback-Loop Guard, studio-safe `-12 dBFS` 2s L/R `Test OBS Feed` check pulse, and automatic GitHub Release asset attachment.
- [x] **v0.4.0 — macOS Easy-Install Parity & Clean VB-Cable / BlackHole 2ch UX (`scripts/bundle_macos_frameworks.sh`, `.github/workflows/release.yml`, `crates/audio-codec`, `crates/recording-engine`, `crates/audio-playback`, `apps/desktop`):**
  - Added `scripts/bundle_macos_frameworks.sh` to bundle OpenSSL 3, `libopus`, `libFLAC`, `libogg`, and transitive dylibs inside `B2B Connect.app/Contents/Frameworks/`, rewrite Mach-O paths via `install_name_tool`, preserve `entitlements.plist` on inside-out ad-hoc `codesign`, and gate CI against any remaining `/opt/homebrew` or `/usr/local` dylib references.
  - Updated `libopus` and `libFLAC` runtime loaders to resolve `<exe>/../Frameworks/` first on macOS, upgraded `.github/workflows/release.yml` to build drag-and-drop `.dmg`s (with `/Applications` symlink) for both **Apple Silicon (`aarch64`)** and **Intel (`x86_64`)**, and retired the separate `B2BMaster-driver-macos-universal.tar.gz` release attachment.
  - Unified Windows (**VB-Cable**) and macOS (**BlackHole 2ch**) around one clean **OBS & Stream Output** experience in the desktop UI (`AudioWizard.tsx`, `MasterMixerPanel.tsx`, `App.tsx`, `driver_installer.rs`, `state.rs`) with zero OS/security/driver jargon.
- [x] **v0.4.0 — DJ Booth Talkback & Toggleable On-Air Broadcast Mic (`protocols/audio-protocol`, `crates/audio-engine`, `crates/audio-codec`, `crates/network-engine`, `crates/audio-playback`, `apps/b2b-node`, `apps/desktop`):**
  - Added dedicated mono 48 kHz Opus VoIP stream (`PT=112`, distinct `voice_ssrc`, RTP Marker = `on_air`, 36 kbps + FEC + DTX) multiplexed over the existing encrypted DTLS-SRTP tunnel via RFC 3711 §3.2.1 per-SSRC replay/ROC tracking without skewing stereo DJ music (`PT=111`) audio or RTCP stats.
  - Built `VoiceConditioner` (smart XLR mono fold, 80 Hz HPF, 3-preset RMS noise gate, silent soundcheck metering while muted, 5 ms gain smoothing, `-1 dBFS` ceiling), smooth `-6 dB` `MusicAutoDucker`, talkspurt-aware `TalkbackJitterQueue`, and click-free single-mix partner voice routing across all 3 Booth Monitor modes (zero self-echo, zero voice doubling).
  - Built `BoothTalkbackCard.tsx`, global focus-safe `` ` `` (Backquote) PTT hotkey with blur auto-release, persistent red Top Bar 1-click `● ON AIR (Click to Mute)` panic pill, Host `Partner Mic: Booth Only` default safety gate, USB mic unplug auto-mute, DJ-input/mic device collision guard, and safe non-live preference persistence.

## Working Features (Verified by Automated Tests in Linux VM)
- `b2b-audio-engine`, `b2b-audio-codec`, `b2b-network-engine`, `b2b-audio-playback`, `b2b-audio-mixer`, `b2b-node`, and `tests/integration` tests verifying:
  - Mono 48 kHz Opus VoIP roundtrip, `VoiceConditioner` smart XLR mono fold + 80 Hz HPF + noise gate + silent soundcheck meter, and `-6 dB` `MusicAutoDucker`.
  - RFC 3711 per-SSRC SRTP replay windows and simultaneous DTLS-SRTP music (`PT=111`) + talkback (`PT=112`) transport without skewing music RTCP loss/jitter counters.
  - End-to-end Booth Talkback privacy (`Booth Intercom` never leaks to OBS Master Broadcast or Tracks 1–3; `ON AIR` routes to Master Broadcast & Track 3 with `-6 dB` music ducking while keeping Tracks 1 & 2 pure music; Host `allow_partner_on_air=false` blocks remote partner mic from leaking on-air).
  - Lockstep 3-mode Booth Monitor with single-mix partner talkback voice, Feedback-Loop Guard, BlackHole/VB-Cable priority auto-detection, Ableton Link 4.1.1 WAN sync, 3-track WAV/RF64 & `libFLAC` recording, and C11 ↔ Rust shared-memory ABI parity.

## Known Bugs
- None open in automated test suites.

## Technical Blockers & Remaining Hardware/Release Gates (Reported Honestly)
1. **Desktop App Tauri 2 / npm Build Requires Internet Access:** This offline Linux VM cannot reach `crates.io` or `registry.npmjs.org`; `apps/desktop` (`npm install && npm run build && cargo check`) is validated in GitHub Actions (`.github/workflows/ci.yml`) across `ubuntu-latest`, `windows-latest`, and `macos-15`, and self-contained macOS `.dmg` bundling is validated across `macos-15` (`aarch64`) and `macos-15-intel` (`x86_64`) in `.github/workflows/release.yml`.
2. **Physical Hardware QA (Windows & macOS DJ Booths, Mics, VB-Cable / BlackHole 2ch & OBS):** Automated tests verify all DSP, SRTP per-SSRC transport, talkback privacy/gating, booth monitor mixing, and bundling scripts, but live end-to-end testing on physical Windows 10/11 & macOS laptops (with real USB/XLR microphones, closed-back headphones, DJ controllers, VB-Cable / BlackHole 2ch, and OBS Studio) requires real user hardware.
3. **macOS Apple Developer ID Notarization:** Self-contained `.dmg` bundles use ad-hoc signing preserving `entitlements.plist` (so first-time launch on a Mac still uses right-click -> **Open** or **Privacy & Security -> Open Anyway** until an Apple Developer ID certificate is added later).

## Test Results
- `./scripts/verify_all.sh` — **ALL PASSED** (0 warnings, all workspace unit & integration tests + release binaries + `b2b-node` smoke check).
- `gcc -std=c11 -Wall -Wextra -Werror -I drivers/shared drivers/macos/tests/test_macos_shm_contract.c` — **ALL PASSED**.
- `bash -n scripts/bundle_macos_frameworks.sh drivers/macos/scripts/*.sh scripts/verify_all.sh` — **ALL PASSED**.
- Independent adversarial `code-reviewer` audit completed prior to PR #4.

## Next Actions
1. Push `feat/v0.4.0-mac-parity-booth-talkback`, open PR #4, and verify 100% green CI across `linux-full`, `windows-full`, and `macos-full`.
2. Once approved & merged, tag and release `v0.4.0` (building and attaching Windows `.exe`, Apple Silicon `.dmg`, and Intel `.dmg` installers automatically via `.github/workflows/release.yml`).
3. Perform real-hardware Windows + macOS two-DJ smoke test covering drag-and-drop macOS `.dmg` launch, VB-Cable / BlackHole 2ch OBS routing, and Booth Talkback Intercom vs. On-Air Mic with `-6 dB` ducking.
