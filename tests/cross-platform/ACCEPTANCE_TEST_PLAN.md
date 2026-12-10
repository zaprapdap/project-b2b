# B2B Connect — Cross-Platform Physical Hardware Acceptance Test Plan (Section 14.5)

> **License:** CC BY 4.0  
> **Note:** Automated Linux/CI suites verify the full Rust audio, Opus, DTLS-SRTP, ICE/TURN, Master Mixer, 3-track WAV/FLAC, C11/Rust shared-memory ABI, and Sync stack. The defining end-to-end physical hardware acceptance test below MUST be executed on real Windows and macOS DJ workstations prior to public 1.0 release.

## Test Topology
- **Computer A (Master Host):** Windows 10/11 (Secure Boot ON) + DJ Application A (e.g., Rekordbox or Serato) + Physical DJ Controller A + Headphones + OBS Studio
- **Computer B (Guest):** macOS (Apple Silicon & Intel test pass) + DJ Application B (e.g., Traktor Pro, VirtualDJ, or Mixxx) + Physical DJ Controller B + Headphones
- **Network:** Two geographically separated residential/venue WAN links connected through a self-hosted `b2b-signaling-server` + `coturn` instance.

## Executable Verification Matrix

| # | Test Scenario | Pass Criteria | Status |
| :--- | :--- | :--- | :--- |
| 1 | **Driver Install & OS Visibility (Windows)** | Signed `B2BMaster.sys` installs via `install_windows_driver.ps1` with Secure Boot ON; `B2B Master` appears in Windows Sound Settings and OBS Studio. | Pending physical Windows + EV attestation cert |
| 2 | **Driver Install & OS Visibility (macOS)** | Signed & notarized `B2BMaster.driver` installs via `.pkg` / `install_macos_driver.sh`; `B2B Master` appears in macOS Audio MIDI Setup and OBS Studio. | Pending physical macOS + Apple Developer ID |
| 3 | **Session Connect & NAT Traversal** | DJ A creates session, sends invite link to DJ B; direct P2P ICE + DTLS-SRTP connects (and TURN fallback verified when direct UDP is firewalled). | Automated verified on Linux; pending WAN hardware QA |
| 4 | **Universal DJ Audio Capture & Monitoring** | DJ A hears DJ B and DJ B hears DJ A cleanly in stereo; independent incoming monitor volume works without altering Master Mix. | Automated verified; pending physical controller QA |
| 5 | **Master Mixer & OBS Capture** | Host adjusts DJ 1 / DJ 2 gain, mute, solo, and opt-in Limiter; OBS Studio captures `B2B Master` cleanly at 48 kHz with zero clipping or glitches during a 30-minute continuous set. | Automated IPC verified; pending physical OBS QA |
| 6 | **3-Track WAV & FLAC Recording** | Explicit recording creates `track_01_dj1`, `track_02_dj2`, `track_03_master`, and `session_manifest.json`; all 3 align cleanly in Reaper/Audacity; simulated crash preserves playable WAV. | Automated verified; pending 60-min hardware soak |
| 7 | **Network Interruption & Recovery** | Unplug Ethernet for 5 seconds on DJ B and reconnect -> B2B Connect detects loss, triggers ICE restart / TURN fallback, and resumes audio cleanly with clear UI status. | Automated verified; pending real WAN unplug QA |
| 8 | **System Sleep/Wake & USB Hot-Unplug** | Sleep/wake laptop and unplug/replug DJ controller -> audio engine and `B2B Master` driver recover cleanly without stale noise or process crash. | Ring epoch recovery verified; pending OS hardware QA |
| 9 | **DJ Software Compatibility Matrix** | Smoke-test universal audio capture + documented sync paths across Rekordbox, Serato DJ Pro, Traktor Pro, VirtualDJ, and Mixxx. | Mixxx/OS2L/MIDI/audio analysis verified; pending vendor apps |
