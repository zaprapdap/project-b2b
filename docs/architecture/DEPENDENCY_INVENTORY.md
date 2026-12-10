# B2B Connect — Dependency Inventory

> **Document License:** CC BY 4.0  
> **Companion File:** `SBOM.spdx.json` (SPDX 2.3 format)

## 1. Core Workspace (`Cargo.toml`) — Zero External Crates Policy

All 12 core crates, 3 protocol crates, the signaling server, and the headless CLI node depend exclusively on the Rust Standard Library (`std`) plus well-audited OS/system C libraries:

| Workspace Crate | Path | License | System / Native Libraries Linked or Loaded |
| :--- | :--- | :--- | :--- |
| `b2b-session-protocol` | `protocols/session-protocol` | `MIT OR CC0-1.0` | None |
| `b2b-audio-protocol` | `protocols/audio-protocol` | `MIT OR CC0-1.0` | None |
| `b2b-sync-protocol` | `protocols/sync-protocol` | `MIT OR CC0-1.0` | None |
| `b2b-telemetry` | `crates/telemetry` | `GPL-3.0-or-later` | None |
| `b2b-audio-codec` | `crates/audio-codec` | `GPL-3.0-or-later` | `libopus` (BSD-3-Clause, runtime loaded) |
| `b2b-audio-engine` | `crates/audio-engine` | `GPL-3.0-or-later` | None |
| `b2b-audio-capture` | `crates/audio-capture` | `GPL-3.0-or-later` | `libasound` (Linux, LGPL-2.1+), WASAPI (Windows), CoreAudio (macOS) |
| `b2b-audio-playback` | `crates/audio-playback` | `GPL-3.0-or-later` | `libasound` (Linux, LGPL-2.1+), WASAPI (Windows), CoreAudio (macOS) |
| `b2b-audio-mixer` | `crates/audio-mixer` | `GPL-3.0-or-later` | None |
| `b2b-recording-engine` | `crates/recording-engine` | `GPL-3.0-or-later` | `libFLAC` (BSD-3-Clause, optional runtime loaded for FLAC) |
| `b2b-virtual-audio` | `crates/virtual-audio` | `GPL-3.0-or-later` | POSIX `shm_open`/`mmap` (Unix) / Win32 `CreateFileMapping` (Windows) |
| `b2b-network-engine` | `crates/network-engine` | `GPL-3.0-or-later` | `OpenSSL 3` (`libssl`, `libcrypto`, Apache-2.0) |
| `b2b-session-manager` | `crates/session-manager` | `GPL-3.0-or-later` | `OpenSSL 3` via `b2b-network-engine` |
| `b2b-sync-engine` | `crates/sync-engine` | `GPL-3.0-or-later` | None |
| `b2b-dj-integrations` | `crates/dj-integrations` | `GPL-3.0-or-later` | None (network/MIDI/bridge protocols) |
| `b2b-signaling-server` | `apps/signaling-server` | `GPL-3.0-or-later` | `OpenSSL 3` (`libssl`, `libcrypto`, Apache-2.0) |
| `b2b-node` | `apps/b2b-node` | `GPL-3.0-or-later` | Inherits core workspace native libs |

## 2. Desktop Shell (`apps/desktop`)

| Ecosystem | Package | Version Constraint | License |
| :--- | :--- | :--- | :--- |
| Cargo | `tauri` | `^2.2` | `MIT OR Apache-2.0` |
| Cargo | `tauri-build` | `^2.0` | `MIT OR Apache-2.0` |
| Cargo | `serde` | `^1.0` | `MIT OR Apache-2.0` |
| Cargo | `serde_json` | `^1.0` | `MIT OR Apache-2.0` |
| npm | `react` | `^19.0.0` | `MIT` |
| npm | `react-dom` | `^19.0.0` | `MIT` |
| npm | `@tauri-apps/api` | `^2.2.0` | `MIT OR Apache-2.0` |
| npm (dev) | `typescript` | `^5.7.0` | `Apache-2.0` |
| npm (dev) | `vite` | `^6.0.0` | `MIT` |
| npm (dev) | `@vitejs/plugin-react` | `^4.3.0` | `MIT` |
| npm (dev) | `@tauri-apps/cli` | `^2.2.0` | `MIT OR Apache-2.0` |

## 3. Native Virtual Audio Drivers (`drivers/`)

| Driver | Toolchain | Dependencies | License |
| :--- | :--- | :--- | :--- |
| `drivers/shared/b2b_shm_ring.h` | C11 / C++17 | `<stdatomic.h>`, `<stdint.h>` | `MIT OR GPL-3.0-or-later` |
| `drivers/macos` (`B2BMaster.driver`) | Xcode / Clang / CMake | Apple `CoreAudio.framework`, `CoreFoundation.framework` | `GPL-3.0-or-later` |
| `drivers/windows` (`B2BMaster.sys` + bridge) | MSVC + Windows Driver Kit (WDK) | WDM `portcls.lib`, `ksguid.lib`, Win32 `ole32`/`avrt` | `GPL-3.0-or-later` |
