# B2B Connect — Persistent Development Status

**Last Updated:** 2026-12-16  
**Current Phase:** **`v0.4.0` Released on GitHub (`main` clean)** — Ready for Real-Hardware Windows/macOS QA & `v0.5.0` Planning  
**Build Environment:** Ubuntu 24.04 x86_64 (`rustc 1.100.0`, `cargo 1.100.0`, `gcc/g++ 13.3`, `clang 18.1`, `node 22.23.5`, `libopus 1.4`, `OpenSSL 3.0.13`, `libFLAC 1.4.3`, `libasound 1.2.11`, `Ableton Link 4.1.1`)

---

## Completed Work
- [x] **v0.1.0 Foundation & Public Launch Infrastructure (Merged via PR #1):** Full Rust audio/WebRTC/mixer/recorder/virtual-audio workspace, macOS `.dmg` + `B2BMaster.driver`, Windows Tauri 2 NSIS `.exe` installer, and verified live self-hosted `wss://` signaling deployment.
- [x] **v0.2.0 — Live Native Ableton Link 4.1.1 WAN Sync & Algoriddim djay Pro Support (Merged via PR #2, Released as `v0.2.0`):** Embedded official `Ableton/link` `Link-4.1.1` C++17 SDK, anti-ping-pong `Tempo Lead -> Follow Partner` WAN sync bridge, Fluid Beatgrid dampening, 1-click Tempo Lead handoff, first-class Algoriddim djay Pro setup guides, and atomic local-only JSON preferences persistence.
- [x] **v0.3.0 — Master Broadcast Output, 3-Mode Booth Monitoring & OBS Test Pulse (Merged via PR #3, Released as `v0.3.0`):** Independent lock-free `BroadcastStreamHandle` audio thread with VB-Cable/VoiceMeeter auto-detection, lockstep 3-mode `PlaybackStreamHandle::spawn_booth_monitor`, comprehensive Feedback-Loop Guard, studio-safe `-12 dBFS` 2s L/R `Test OBS Feed` check pulse, and automatic GitHub Release asset attachment.
- [x] **v0.4.0 — macOS Easy-Install Parity, DJ Booth Talkback & On-Air Mic, and Clean VB-Cable / BlackHole 2ch UX (Merged via PR #4, Released as `v0.4.0` on 2026-12-11):**
  - **Self-Contained macOS `.dmg` Packaging (`scripts/bundle_macos_frameworks.sh`, `.github/workflows/release.yml`, `crates/audio-codec`, `crates/recording-engine`):** Bundled OpenSSL 3, `libopus`, `libFLAC`, `libogg`, and transitive dylibs inside `B2B Connect.app/Contents/Frameworks/`, rewritten via `install_name_tool`, ad-hoc signed inside-out preserving `entitlements.plist`, and gated in CI against `/opt/homebrew` or `/usr/local` refs. Published dual-arch drag-and-drop installers (`B2B.Connect_0.4.0_aarch64.dmg` for Apple Silicon and `B2B.Connect_0.4.0_x86_64.dmg` for Intel), Windows installer (`B2B.Connect_0.4.0_x64-setup.exe`), and Linux binaries (`b2b-connect-linux-x86_64.tar.gz`), retiring the separate `B2BMaster-driver-macos-universal.tar.gz` release attachment.
  - **Clean OBS & Virtual Cable UX (`apps/desktop`, `crates/audio-playback`):** Unified Windows (**VB-Cable**) and macOS (**BlackHole 2ch**) around one jargon-free **OBS & Stream Output** experience (plus OBS **Application Audio Capture** guidance).
  - **DJ Booth Talkback & Toggleable On-Air Broadcast Mic (`protocols/audio-protocol`, `crates/audio-engine`, `crates/audio-codec`, `crates/network-engine`, `crates/audio-playback`, `apps/b2b-node`, `apps/desktop`):** Added dedicated mono 48 kHz Opus VoIP stream (`PT=112`, distinct `voice_ssrc`, RTP Marker = `on_air`, 36 kbps + FEC + DTX) over the existing encrypted DTLS-SRTP tunnel via RFC 3711 §3.2.1 per-SSRC tracking, `VoiceConditioner` (smart XLR mono fold, 80 Hz HPF, 3-preset RMS noise gate, silent soundcheck meter while muted, 5 ms smoothing, `-1 dBFS` ceiling), smooth `-6 dB` `MusicAutoDucker`, talkspurt-aware `TalkbackJitterQueue`, single-mix partner voice routing across all 3 Booth Monitor modes, `BoothTalkbackCard.tsx`, focus-safe `` ` `` PTT hotkey with blur auto-release, persistent red Top Bar `● ON AIR (Click to Mute)` panic pill, Host `Partner Mic: Booth Only` default safety gate, USB mic unplug auto-mute, and DJ-input/mic collision guard.
- [x] **Team Workflow Optimization (`AGENTS.md`, `.agents/skills/b2b-agent-team/SKILL.md`):** Switched multi-agent charter to **Quota-Smart Mode** (direct plain-English updates without unnecessary subagent spawns; `code-reviewer` once per substantial PR; `product-strategist` on demand).

## Working Features (Verified by Automated Tests & GitHub Actions)
- `b2b-audio-engine`, `b2b-audio-codec`, `b2b-network-engine`, `b2b-audio-playback`, `b2b-audio-mixer`, `b2b-node`, and `tests/integration` tests verifying:
  - Mono 48 kHz Opus VoIP roundtrip, `VoiceConditioner` smart XLR mono fold + 80 Hz HPF + noise gate + silent soundcheck meter, and `-6 dB` `MusicAutoDucker`.
  - RFC 3711 per-SSRC SRTP replay windows and simultaneous DTLS-SRTP music (`PT=111`) + talkback (`PT=112`) transport without skewing music RTCP loss/jitter counters.
  - End-to-end Booth Talkback privacy (`Booth Intercom` never leaks to OBS Master Broadcast or Tracks 1–3; `ON AIR` routes to Master Broadcast & Track 3 with `-6 dB` music ducking while keeping Tracks 1 & 2 pure music; Host `allow_partner_on_air=false` blocks remote partner mic from leaking on-air).
  - Lockstep 3-mode Booth Monitor with single-mix partner talkback voice, Feedback-Loop Guard, BlackHole/VB-Cable priority auto-detection, Ableton Link 4.1.1 WAN sync, 3-track WAV/RF64 & `libFLAC` recording, and C11 ↔ Rust shared-memory ABI parity.
- Published GitHub Release **`v0.4.0`** (`https://github.com/zaprapdap/project-b2b/releases/tag/v0.4.0`) with all 4 cross-platform artifacts attached cleanly.

## Known Bugs
- None open in automated test suites.

## Technical Blockers & Remaining Hardware/Release Gates (Reported Honestly)
1. **Desktop App Tauri 2 / npm Build Requires Internet Access:** This offline Linux VM cannot reach `crates.io` or `registry.npmjs.org`; `apps/desktop` (`npm install && npm run build && cargo check`) is validated in GitHub Actions (`.github/workflows/ci.yml`) across `ubuntu-latest`, `windows-latest`, and `macos-15`, and self-contained macOS `.dmg` bundling is validated across `macos-15` (`aarch64`) and `macos-15-intel` (`x86_64`) in `.github/workflows/release.yml`.
2. **Physical Hardware QA (Windows & macOS DJ Booths, Mics, VB-Cable / BlackHole 2ch & OBS):** Automated tests verify all DSP, SRTP per-SSRC transport, talkback privacy/gating, booth monitor mixing, and bundling scripts, but live end-to-end testing on physical Windows 10/11 & macOS laptops (with real USB/XLR microphones, closed-back headphones, DJ controllers, VB-Cable / BlackHole 2ch, OBS Studio, and drag-and-drop `.dmg` launch) still requires real user hardware.
3. **macOS Apple Developer ID Notarization:** Self-contained `.dmg` bundles use ad-hoc signing preserving `entitlements.plist` (so first-time launch on a Mac still uses right-click -> **Open** or **System Settings -> Privacy & Security -> Open Anyway** until an Apple Developer ID certificate is added later).

## Test Results
- Local Linux VM (`v0.4.0` pre-merge): `./scripts/verify_all.sh` — **ALL PASSED** (0 warnings); C11 SHM contract test (`gcc -std=c11 -Wall -Wextra -Werror`) — **ALL PASSED**; `bash -n` on all scripts — **ALL PASSED**; independent `code-reviewer` audit completed and all findings resolved.
- GitHub Actions Cross-Platform CI (`48891222337` on PR #4 & `48893844044` on `main`) — **100% GREEN** across `linux-full`, `macos-full`, and `windows-full`.
- GitHub Actions Release Packaging (`48893868961` on tag `v0.4.0`) — **5/5 JOBS GREEN** (Release verification, Windows NSIS `.exe`, Apple Silicon `.dmg`, Intel `.dmg`, Linux archive).

## Next Actions
1. **Real-Hardware QA on `v0.4.0`:** Download the published `v0.4.0` installers on physical Windows and/or macOS laptops and verify:
   - macOS drag-and-drop `.dmg` launch (first-time right-click -> **Open**).
   - Audio Wizard capture + VB-Cable (Windows) / BlackHole 2ch (macOS) routing + **`Test OBS Feed`** pulse into OBS Studio.
   - 3-mode Booth Monitoring, Ableton Link BPM sync, and live two-DJ Booth Talkback (**Booth Intercom** privacy vs. **ON AIR** `-6 dB` ducking).
2. **Hardware Bug-Fix Pass (`v0.4.1`) or `v0.5.0` Planning:** Batch any real-hardware issues into a targeted fix PR, then scope `v0.5.0` (e.g., Apple Developer ID notarization, global/MIDI/Stream Deck PTT, OBS Browser Source overlay, or isolated vocal recording stems).
