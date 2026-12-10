# Third-Party Licenses & Attribution

B2B Connect is free and open-source software:
- **Main Desktop Application, Audio/Network/Mixer/Sync Engines, Virtual Audio Drivers, Signaling Server:** GNU General Public License v3.0 or later (`GPL-3.0-or-later`)
- **Wire Protocol Specifications (`protocols/*`):** Dual-licensed `MIT OR CC0-1.0`
- **Documentation (`docs/*`):** Creative Commons Attribution 4.0 International (`CC-BY-4.0`)

All third-party libraries and referenced specifications below have been audited for strict compatibility with `GPL-3.0-or-later`. No proprietary or mandatory paid dependencies are used.

---

## Runtime & System Library Dependencies (Core Rust Workspace)

| Component | Version / Baseline | License | GPL-3.0+ Compatible | Usage | Upstream |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **libopus** | 1.4.x / 1.5.x | BSD-3-Clause | Yes | 48 kHz stereo real-time audio encoding, decoding, FEC, PLC (`crates/audio-codec`) | https://opus-codec.org/ |
| **OpenSSL** | 3.0.x+ | Apache-2.0 | Yes (GPLv3+ compatible) | DTLS 1.2 `use_srtp`, SRTP AES-128-CTR & HMAC-SHA1, TLS/WSS, SHA-1/SHA-256, CSPRNG (`crates/network-engine`, `apps/signaling-server`, `crates/session-manager`) | https://www.openssl.org/ |
| **libFLAC** | 1.4.x | BSD-3-Clause | Yes | Optional lossless FLAC multitrack audio recording (`crates/recording-engine`) | https://xiph.org/flac/ |
| **Ableton Link** | 4.1.1 (`third_party/ableton-link`) | GPL-2.0-or-later | Yes (GPLv3+ compatible) | Native local Ableton Link BPM & beat-phase bridge (`crates/dj-integrations`) | https://github.com/Ableton/link |
| **Asio Standalone** | Bundled submodule of Ableton Link | BSL-1.0 | Yes (Boost Software License 1.0) | Header-only C++17 async UDP/multicast networking required by Ableton Link | https://github.com/chriskohlhoff/asio |
| **ALSA (`libasound`)** | 1.2.x (Linux only) | LGPL-2.1-or-later | Yes | Linux native audio device enumeration, capture, and playback | https://www.alsa-project.org/ |
| **Apple Core Audio / CoreFoundation** | macOS SDK (macOS only) | Apple System Library (GPLv3 §1 System Library exception) | Yes | Native macOS audio I/O & `AudioServerPlugIn` virtual device | https://developer.apple.com/documentation/coreaudio |
| **Windows Audio Session API (WASAPI) & WDK PortCls/WaveRT** | Windows 10/11 SDK/WDK (Windows only) | Microsoft System Library (GPLv3 §1 System Library exception) | Yes | Native Windows audio I/O & `B2BMaster.sys` virtual device | https://learn.microsoft.com/windows-hardware/drivers/audio/ |

---

## Desktop Application Dependencies (`apps/desktop`)

| Component | Version | License | GPL-3.0+ Compatible | Usage | Upstream |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Tauri** | 2.x | MIT OR Apache-2.0 | Yes | Native desktop shell & Rust↔WebView IPC (`apps/desktop/src-tauri`) | https://tauri.app/ |
| **serde / serde_json** | 1.x | MIT OR Apache-2.0 | Yes | Tauri command argument/event serialization & local preferences | https://serde.rs/ |
| **React & React DOM** | 19.x / 18.x | MIT | Yes | Desktop UI rendering (`apps/desktop/src`) | https://react.dev/ |
| **TypeScript** | 5.x | Apache-2.0 | Yes | Type-safe frontend development | https://www.typescriptlang.org/ |
| **Vite** | 6.x | MIT | Yes | Frontend bundler and dev server | https://vite.dev/ |
| **@tauri-apps/api** | 2.x | MIT OR Apache-2.0 | Yes | Frontend TypeScript IPC bridge to Tauri 2 Rust backend | https://github.com/tauri-apps/tauri |

---

## Self-Hosted Infrastructure Dependencies (`infrastructure/`)

| Component | Version | License | GPL-3.0+ Compatible | Usage | Upstream |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **coturn** | 4.6+ | BSD-3-Clause | Yes (standalone daemon) | Self-hostable STUN/TURN NAT traversal relay | https://github.com/coturn/coturn |
| **Prometheus** (optional) | 2.x / 3.x | Apache-2.0 | Yes (standalone service) | Optional signaling server metrics scraping | https://prometheus.io/ |
| **Grafana** (optional) | 11.x | AGPL-3.0 | Yes (standalone service) | Optional operator monitoring dashboard | https://grafana.com/ |

---

## Reference Architectures & Inspirations Audited (No Unattributed Code Copied)

- **Microsoft `Windows-driver-samples` (`SimpleAudioSample` / `SYSVAD`)** — MIT License (`drivers/windows/` architecture modeled after WaveRT/PortCls patterns).
- **Existential Audio `BlackHole`** — GPL-3.0 (referenced for macOS `AudioServerPlugIn` lifecycle conventions; `drivers/macos/` is an independent clean-room implementation tailored to B2B Connect's shared-memory ring buffer).
- **gavv `libASPL`** — MIT License (referenced for Core Audio HAL sandbox & property conventions).
- **SonoBus / AOO** — GPL-3.0 / permissive (evaluated in Phase 1 feasibility; no source copied).
- **Open Sound to Light (OS2L)** — Open JSON/TCP specification used for VirtualDJ integration.

---

## License Compatibility Verification Notes

1. **Apache-2.0 + GPL-3.0-or-later:** Explicitly compatible under GPLv3 (Apache-2.0 is incompatible with GPLv2-only, which is one reason B2B Connect uses `GPL-3.0-or-later`).
2. **GPL-2.0-or-later (Ableton Link) + BSL-1.0 (Asio) + GPL-3.0-or-later:** Explicitly compatible (`GPL-2.0-or-later` allows distribution under GPLv3+; `BSL-1.0` is an FSF-approved GPL-compatible permissive license).
3. **BSD-3-Clause / MIT / CC0-1.0 + GPL-3.0-or-later:** One-way compatible; original copyright notices and disclaimers are preserved here and in distribution packages.
4. **LGPL-2.1-or-later + GPL-3.0-or-later:** Explicitly compatible (LGPL-2.1 §3 allows relicensing/combining under GPLv3+).
5. **System Libraries (macOS CoreAudio, Windows Win32/WASAPI/WDK):** Covered by GNU GPLv3 Section 1 "System Libraries" exception.
