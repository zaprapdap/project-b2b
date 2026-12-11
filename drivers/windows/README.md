# Legacy Windows Kernel Driver (`B2BMaster.sys`) — Retired in v0.3.0

**Status:** Archived / Reference Only (Not bundled or required since **B2B Connect v0.3.0**).

## Why `B2BMaster.sys` Was Retired on Windows

Microsoft Windows 10 and 11 (with Secure Boot enabled) require a Microsoft Hardware Dev Center
**WHQL Kernel Attestation signature** (backed by a registered corporate EV signing certificate)
for any `.sys` kernel audio driver to load without forcing end users to disable Secure Boot
(`bcdedit /set testsigning on`).

In **v0.3.0**, B2B Connect eliminated that friction completely on Windows by introducing a built-in,
dedicated **Master Broadcast Output (WASAPI)** playback bus inside the desktop app:

- **Recommended OBS / Audacity / Reaper setup (Secure Boot ON):** Pair B2B Connect's Master
  Broadcast Output with free, Microsoft-signed **VB-Cable** (never bundled; auto-detected in
  **Audio & Wizard -> Step 5** as `CABLE Input`, captured in OBS as `CABLE Output`).
- **Zero-extra-install OBS setup:** Route Master Broadcast Output to any spare Windows playback
  output for OBS `Audio Output Capture`, or capture B2B Connect directly via OBS Studio's built-in
  `Application Audio Capture (BETA)`.
- **macOS (`drivers/macos/`)** continues to ship our native user-space `B2BMaster.driver` Core Audio
  HAL plug-in, which runs cleanly under `_coreaudiod` with no kernel extension required.

The legacy WaveRT driver, IOCTL bridge, and installer sources in this directory remain preserved in
git strictly for historical/developer reference and are no longer compiled or shipped by default.
