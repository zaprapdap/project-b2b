# B2B Connect — Installation & Self-Hosting Guide

> **License:** CC BY 4.0

## 1. Desktop Application & Virtual Audio Device (`B2B Master`)

### macOS (Apple Silicon & Intel, macOS 12+)
1. Install runtime libraries (for building from source):
   ```bash
   brew install opus flac openssl@3 cmake node rust
   ```
2. Build and install the **B2B Master** Core Audio HAL plug-in (user-space, no kernel extension):
   ```bash
   cmake -S drivers/macos -B drivers/macos/build
   cmake --build drivers/macos/build --config Release
   ./drivers/macos/scripts/install_macos_driver.sh
   ```
   - *OS Permission Prompt:* Installing into `/Library/Audio/Plug-Ins/HAL/` requires your macOS administrator password and reloads `coreaudiod`.
   - *Official Releases:* Distribution `.pkg` bundles must be signed and notarized with Apple Developer ID certificates (`drivers/macos/scripts/sign_and_notarize.sh`).
3. Build the Tauri 2 Desktop App:
   ```bash
   cd apps/desktop
   npm install
   npm run tauri build
   ```
4. To uninstall the macOS virtual audio device:
   ```bash
   ./drivers/macos/scripts/uninstall_macos_driver.sh
   ```

### Windows 10 & 11 (x64 — Zero Custom Kernel Drivers, Secure Boot ON)
1. **End-User Install (Recommended):** Download and run the **B2B Connect Windows NSIS installer** (`.exe`) from [GitHub Releases](https://github.com/zaprapdap/project-b2b/releases).
   - **No unsigned `.sys` kernel driver is installed or required** (as of v0.3.0, the legacy `B2BMaster.sys` kernel driver in `drivers/windows/` is retired/deprecated so Windows Secure Boot stays ON).
   - For the cleanest OBS Studio / Audacity / Reaper capture, install free, Microsoft-signed **[VB-Cable](https://vb-audio.com/Cable/)** (external third-party download; never bundled) and click **Refresh & Auto-Detect** in **2. Audio & Wizard -> Step 5** — or leave Master Broadcast Output **Off** and use OBS Studio's built-in **Application Audio Capture** with Booth Monitor set to **Master Mix**.
2. **Building from Source (Windows Developers):**
   - Install Visual Studio 2022 (C++ Desktop workload), Node.js 22+, Rust, vcpkg (`opus:x64-windows`, `libflac:x64-windows`), and OpenSSL 3. *(No Windows Driver Kit / WDK needed!)*
   - Build the Tauri 2 Desktop App:
     ```powershell
     cd apps\desktop
     npm install
     npm run tauri build
     ```
3. **Uninstalling:** Use standard Windows **Settings -> Apps -> Installed apps -> B2B Connect -> Uninstall** (no kernel driver removal required).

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
