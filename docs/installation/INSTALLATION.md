# B2B Connect — Installation & Self-Hosting Guide

> **License:** CC BY 4.0

## 1. Desktop Application Installation

### macOS (Apple Silicon & Intel, macOS 12+)
1. **End-User Install (Recommended — Zero Homebrew or Terminal Required):**
   - Download the macOS `.dmg` installer for your Mac from [GitHub Releases](https://github.com/zaprapdap/project-b2b/releases):
     - **Apple Silicon (M1 / M2 / M3 / M4):** `B2B.Connect_0.4.0_aarch64.dmg`
     - **Intel Mac:** `B2B.Connect_0.4.0_x86_64.dmg`
   - Open the `.dmg` and drag **B2B Connect** into **Applications**.
   - On first launch, if macOS shows an unverified developer prompt (until Apple Developer ID notarization is added), right-click **B2B Connect** in Applications and choose **Open** (or allow it in **System Settings -> Privacy & Security -> Open Anyway**).
   - When prompted, allow **Microphone** access (required by macOS for both DJ audio interfaces and optional Booth Talkback mics) and **Local Network** access (if using Ableton Link BPM sync).
   - **Optional OBS Studio Virtual Cable:** For dedicated OBS / Audacity / Reaper capture, install free **[BlackHole 2ch](https://existential.audio/blackhole/)** and click **Refresh & Auto-Detect** in **2. Audio & Wizard -> Step 5** — or use OBS Studio's built-in **macOS Audio Capture -> Application Audio Capture** targeting **B2B Connect**.
2. **Building from Source (macOS Developers):**
   ```bash
   brew install opus flac openssl@3 cmake node rust
   cd apps/desktop
   npm install
   npm run tauri build
   # Optional: bundle Homebrew dylibs inside B2B Connect.app for standalone distribution:
   ../../scripts/bundle_macos_frameworks.sh src-tauri/target/release/bundle/macos/B2B\ Connect.app
   ```
3. **Uninstalling:** Drag **B2B Connect** from **Applications** to the Trash.

### Windows 10 & 11 (x64)
1. **End-User Install (Recommended):** Download and run the **B2B Connect Windows installer** (`.exe`) from [GitHub Releases](https://github.com/zaprapdap/project-b2b/releases).
   - **Optional OBS Studio Virtual Cable:** For dedicated OBS / Audacity / Reaper capture, install free **[VB-Cable](https://vb-audio.com/Cable/)** and click **Refresh & Auto-Detect** in **2. Audio & Wizard -> Step 5** — or leave OBS & Stream Output **Off**, switch Booth Monitor to **Master Mix**, and use OBS Studio's built-in **Application Audio Capture** targeting **B2B Connect**.
2. **Building from Source (Windows Developers):**
   - Install Visual Studio 2022 (C++ Desktop workload), Node.js 22+, Rust, vcpkg (`opus:x64-windows`, `libflac:x64-windows`), and OpenSSL 3.
   - Build the Tauri 2 Desktop App:
     ```powershell
     cd apps\desktop
     npm install
     npm run tauri build
     ```
3. **Uninstalling:** Use standard Windows **Settings -> Apps -> Installed apps -> B2B Connect -> Uninstall**.

---

## 2. Self-Hosting Signaling & TURN Server (`coturn`)

B2B Connect requires **zero paid APIs or proprietary cloud services**. You can self-host the entire backend on any small Linux VPS (1 vCPU, 1 GB RAM):

1. Set a strong shared secret (32 random hex bytes) in both `infrastructure/coturn/turnserver.conf` (`static-auth-secret=...`) and your `.env` file (`B2B_COTURN_SECRET=...`), plus your domain (`PUBLIC_DOMAIN=b2b.yourdomain.org`, `SIGNALING_DOMAIN=b2b.yourdomain.org`).
2. Open firewall ports:
   - `TCP 80, 443` (Caddy automatic Let's Encrypt HTTPS + `wss://` signaling)
   - `UDP/TCP 3478` and `TCP 5349` (STUN / TURN / TURNS)
   - `UDP 49152-65535` (TURN relay media ports)
3. Launch the complete stack:
   ```bash
   cd infrastructure/deployment
   docker compose up -d --build
   ```
4. Verify health:
   ```bash
   curl https://b2b.yourdomain.org/healthz
   ```
5. Enter `wss://b2b.yourdomain.org/ws` under **Settings -> Signaling Server URL** in B2B Connect.
