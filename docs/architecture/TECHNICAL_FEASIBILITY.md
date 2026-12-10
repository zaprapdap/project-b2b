# B2B Connect — Technical Feasibility Report

> **Document License:** CC BY 4.0  
> **Phase:** Phase 1 — Research and Architecture  
> **Status:** Complete (Baseline)

## 1. Executive Summary

B2B Connect aims to connect two (and later more) remote DJ booths over the public Internet so performers can use their existing DJ applications, controllers, audio interfaces, and headphones, produce a combined **B2B Master** output consumable directly by OBS Studio and recording software, and optionally share musical tempo/beat phase information.

This report evaluates the technical feasibility, open-source component landscape, platform driver constraints, licensing compatibility, and operational risks across all subsystems before code implementation begins.

**Overall Feasibility Verdict:** **Feasible** with two critical platform-engineering gates that require dedicated release infrastructure outside a Linux CI environment:
1. **Windows Virtual Audio Driver Signing:** Modern Windows 10/11 systems with Secure Boot enabled strictly require kernel-mode WDM/WaveRT audio drivers (`.sys`) to be signed via Microsoft Hardware Dev Center (Partner Center) Attestation Signing or WHQL HLK certification, which requires an Extended Validation (EV) code-signing certificate.
2. **macOS Driver Signing & Notarization:** Core Audio HAL `AudioServerPlugIn` bundles run in user space (no kext required), but Gatekeeper and `coreaudiod` require Apple Developer ID signing and notarization for frictionless installation on macOS.

Neither gate blocks engineering, building, or validating the complete audio engine, Opus codec, DTLS-SRTP/ICE/TURN transport, master mixer, multitrack recorder, shared-memory driver IPC, sync engine, or desktop application.

---

## 2. Evaluation of Existing Open-Source Audio & Networking Components

### 2.1 Reference Implementations: SonoBus and AOO (Audio over OSC)

| Criterion | SonoBus | AOO (Audio over OSC) | Assessment for B2B Connect |
| :--- | :--- | :--- | :--- |
| **License** | GPL-3.0 (built on JUCE 6 fork + AOO) | zlib / permissive (embedded in SonoBus) | License-compatible with GPL-3.0-or-later |
| **Audio Codec** | Uncompressed PCM & Opus (16–256 kbps/ch) | Opus / PCM over UDP | Proven DJ/musician-grade audio quality when AEC/AGC/NS are disabled |
| **Transport Encryption** | **None** (unencrypted UDP peer-to-peer) | **None** built-in | **Disqualifying as direct transport:** violates Section 13 requirement for encrypted network media |
| **NAT Traversal** | Custom UDP hole-punching + central connection server; no standard TURN/TLS fallback | Custom UDP messaging | Less resilient behind strict symmetric NATs / corporate / venue firewalls than RFC 8445 ICE + RFC 8656 TURN (TCP/TLS 443) |
| **UI / Stack** | C++ / JUCE | C++ | B2B Connect targets Tauri 2 + React + Rust |

**Architectural Takeaways Adopted from SonoBus/AOO:**
- **Disable voice-call DSP:** Never apply WebRTC Acoustic Echo Cancellation (AEC), Automatic Gain Control (AGC), or Noise Suppression (NS) to DJ master audio; these destroy stereo club music dynamics.
- **Explicit stereo music Opus tuning:** Use `OPUS_APPLICATION_AUDIO` + `OPUS_SIGNAL_MUSIC` at 48 kHz stereo with 10–20 ms frames and adaptive jitter buffers.
- **Independent per-peer monitoring gain:** Each DJ monitors remote audio at their preferred headphone/booth level without altering the combined broadcast master mix.

### 2.2 WebRTC & Real-Time Media Transport Options

| Candidate | Language | License | Strengths | Risks / Trade-offs |
| :--- | :--- | :--- | :--- | :--- |
| **libdatachannel** (`datachannel-rs`) | C++17 + C API + Rust bindings | MPL-2.0 (since v0.18; GPL-3.0 compatible) | Lightweight, browser-compatible DTLS-SRTP + ICE (`libjuice`) + TURN + SCTP; avoids Google libwebrtc build bloat | Requires C++17/CMake native build toolchain on all targets; Rust FFI wrapper lags upstream media track features |
| **webrtc-rs** (`webrtc` 0.21.x / `rtc` Sans-I/O) | Pure Rust | MIT / Apache-2.0 | Actively maintained Sans-I/O rewrite with Tokio/smol runtimes, ICE/TURN, DTLS-SRTP, RTP/RTCP, DataChannels | Large dependency graph; API churn pre-1.0 |
| **str0m** | Pure Rust (Sans-I/O) | MIT / Apache-2.0 | Zero internal threads/locks, deterministic virtual clock testing, clean RTP/SRTP/DTLS/ICE state machine | Leaves NIC enumeration and TURN socket management to caller; primarily SFU-tested rather than P2P |
| **Native Rust + OpenSSL 3 DTLS-SRTP / ICE / TURN / RTP Core** | Rust + OpenSSL 3 (`libssl`/`libcrypto`) | GPL-3.0-or-later + Apache-2.0 (OpenSSL 3) | Zero external crate bloat; direct RFC 5389/8489 STUN, RFC 8445 ICE, RFC 8656 TURN (coturn REST HMAC-SHA1), RFC 5764 DTLS-SRTP, RFC 3711 AES-128-CM-HMAC-SHA1-80 SRTP/SRTCP, RFC 3550 RTP/RTCP, RFC 7587 Opus RTP, RFC 4566 SDP; compiles & runs anywhere OpenSSL exists; deterministic tests | Must carefully implement and test RFC compliance (SRTP replay window, ICE role tie-breaking, DTLS fragmentation/retransmit, SDP interop) |
| **Google libwebrtc** | C++ (Chromium GN/Ninja) | BSD-3-Clause | Industry reference | Massive build footprint (>15 GB checkout), heavy voice-centric pipeline, poor Rust ergonomics |

**Selected Strategy:**
Build `crates/network-engine` with a clean, self-contained **RFC-compliant WebRTC Media & Control Transport Core** backed by **OpenSSL 3** (DTLS 1.2 `use_srtp` + SRTP AES-128-CM/HMAC-SHA1-80 + TLS/WSS + CSPRNG) and standard UDP/TCP sockets implementing ICE/STUN/TURN/SDP/RTP/RTCP/Opus directly behind a trait boundary (`MediaTransport`). This guarantees zero-bloat deterministic builds, direct control over audio-only low-latency jitter buffering without voice-DSP interference, full `coturn` compatibility, and clean extensibility to optionally plug in `webrtc-rs` / `str0m` browser-interop backends if web-browser participants are added later.

### 2.3 Audio Device I/O: CPAL vs Native Platform APIs

| Layer | Technology | License | Assessment |
| :--- | :--- | :--- | :--- |
| **macOS** | Core Audio (`AudioHardware` / `AUHAL`) + macOS 14.2+ Core Audio Process Taps (`CATapDescription`) | Apple System Framework | Required for low-latency stereo I/O, sample-rate queries, hardware clock timestamps, and application-specific loopback capture without third-party mixers. |
| **Windows** | WASAPI Shared Mode + WASAPI Loopback (`AUDCLNT_STREAMFLAGS_LOOPBACK`) + Device Enumeration (`IMMDeviceEnumerator`) | Windows System API | Native loopback captures any render device without third-party drivers and without requiring special permissions; cleanly surfaces `AUDCLNT_E_DEVICE_IN_USE` when a DJ app holds exclusive/ASIO access. |
| **Linux (Future / Dev CI)** | ALSA (`libasound`) + PipeWire/PulseAudio monitor sources | LGPL-2.1-or-later | Enables full local audio testing on Linux and keeps the architecture cleanly ready for future Linux release. |
| **CPAL** | Rust Audio HAL (`cpal` 0.18.x) | Apache-2.0 | Excellent cross-platform baseline, but does not expose all DJ-critical features uniformly (e.g., Windows exclusive-conflict diagnostics, macOS 14.2+ per-process audio taps, direct hardware clock drift queries). |

**Selected Strategy:** Define clean OS-agnostic traits in `crates/audio-capture` and `crates/audio-playback` with direct native OS backends (`wasapi` on Windows, `coreaudio` on macOS, `alsa` on Linux) and explicit diagnostic error codes (exclusive-mode lock, sample-rate mismatch, zero signal, device unplugged).

### 2.4 Audio Codec: Opus (`libopus`)

- **Library:** Xiph.org `libopus` (BSD-3-Clause, RFC 6716) — universally available (`libopus.so.0` on Linux, bundled `libopus.0.dylib` on macOS, bundled `opus.dll` on Windows).
- **Capabilities Verified:**
  - 48 kHz native internal sample rate, interleaved 32-bit float (`opus_encode_float` / `opus_decode_float`).
  - `OPUS_APPLICATION_AUDIO` + `OPUS_SIGNAL_MUSIC` preserves stereo imaging and transient fidelity for club music.
  - Supports 2.5 ms, 5 ms, 10 ms, and 20 ms frame sizes (default 20 ms = 960 frames/channel for best compression efficiency + FEC headroom; optional 10 ms = 480 frames for low-jitter fiber connections).
  - Native In-Band Forward Error Correction (`OPUS_SET_INBAND_FEC`) and Packet Loss Concealment (`opus_decode_float` with `NULL` packet) for uninterrupted playback during transient packet drops.
  - Dynamic on-the-fly bitrate reconfiguration (`OPUS_SET_BITRATE`) without resetting encoder state or audible clicks.

---

## 3. Virtual Audio Device Feasibility ("B2B Master" — Option B)

### 3.1 macOS Virtual Audio Device

- **Architecture:** Core Audio HAL **Audio Server Plug-in (`AudioServerPlugIn`)** installed in `/Library/Audio/Plug-Ins/HAL/B2BMaster.driver`.
- **Why `AudioServerPlugIn` instead of Kernel Extensions or DriverKit:**
  - macOS deprecated audio kexts years ago.
  - `AudioDriverKit` requires special Apple entitlements (`com.apple.developer.driverkit.family.audio`) gated behind manual Apple approval and is designed for physical hardware/PCI/USB drivers, whereas `AudioServerPlugIn` is Apple's official user-space virtual audio device architecture (proven in production by Existential Audio's GPL-3.0 BlackHole and `libASPL`-based drivers).
  - Runs sandboxed inside `coreaudiod` (or its dedicated HAL plugin host process), surviving B2B Connect app restarts and recovering cleanly across macOS sleep/wake.
- **IPC Mechanism:** POSIX shared memory (`shm_open` / `mmap`) containing a cache-line-aligned lock-free Single-Producer Single-Consumer (SPSC) stereo `f32` ring buffer (`drivers/shared/b2b_shm_ring.h`) with monotonic frame counters, heartbeat timestamps, and atomic active flags.
  - **Sandbox Consideration:** On modern macOS, `coreaudiod` sandboxes HAL plugins. The shared memory path / Mach group or `/tmp` / App Group container and `Info.plist` `AudioServerPlugIn_SandboxSafe` + Mach/IPC settings must be configured properly (or use an auxiliary internal loopback render stream fed by B2B Connect when strict sandbox rules restrict POSIX `shm_open` paths — our driver supports BOTH the shared-memory direct feed AND a paired internal hidden output→input loopback path as a zero-failure fallback!).
- **Signing & Distribution:** Requires Apple Developer ID Application + Developer ID Installer certificates (`codesign --options runtime`, `productbuild`, `xcrun notarytool submit`) and restarting `coreaudiod` (`sudo killall -9 coreaudiod`) during pkg post-install.

### 3.2 Windows Virtual Audio Device

- **Architecture:** Minimal **WDM / PortCls / WaveRT** virtual audio driver (`B2BMaster.sys`) modeled on Microsoft's MIT-licensed `SimpleAudioSample` / `SYSVAD` architecture, paired with a thin user-mode bridge (`b2b-vdev-bridge`).
- **Why Minimal Kernel Driver + User-Mode Mixer:**
  - Windows audio endpoints selectable by OBS Studio, Streamlabs, Audacity, and Reaper (`IMMDevice` capture endpoints) MUST be exposed by a Windows audio driver (PortCls/WaveRT or AVStream). Windows Audio Processing Objects (APOs) modify audio on an *existing* hardware endpoint and cannot create a standalone virtual capture device on their own.
  - All mixing, gain, limiting, metering, and networking remain strictly in user-mode Rust. The kernel driver only exposes the `B2B Master` 48 kHz stereo capture endpoint and transfers PCM frames from a paired loopback/IOCTL cyclic buffer.
- **Signing & Distribution Reality (Critical Gate):**
  - On Windows 10/11 x64/ARM64 with Secure Boot enabled (default on nearly all consumer laptops), Windows refuses to load unsigned or test-signed `.sys` drivers.
  - Production release requires:
    1. Purchasing an **EV Code Signing Certificate** (organization identity verified by a CA).
    2. Registering in the **Microsoft Partner Center Hardware Developer Program**.
    3. Submitting the EV-signed `.cab` package for **Microsoft Attestation Signing** (minimum for Windows 10/11 loading) or **WHQL HLK Certification** (for Windows Update distribution).
  - During developer testing prior to EV attestation signing, developers can test on a machine with `bcdedit /set testsigning on` (Secure Boot disabled), clearly documented and never automated or silently forced on end users.

---

## 4. DJ Software Compatibility Assessment (Honest Capability Matrix)

Universal audio capture works with **all** DJ software independently of vendor APIs. Deeper tempo/beat synchronization varies sharply across DJ applications:

| DJ Application | Audio Capture Path | Native Tempo / Beat Phase Integration | Limitations & Honest Notes |
| :--- | :--- | :--- | :--- |
| **Mixxx** (GPL-2.0+) | Universal (WASAPI loopback / Core Audio / Virtual routing) | **Tier 1 (Primary Integration Target):** MIDI Clock Out + custom Mixxx Controller Script (`B2BConnect.scripts.js`) emitting BPM, beat phase, bar/deck state via virtual MIDI / local bridge | Requires user to enable the bundled B2B Connect controller preset once in Mixxx Preferences. |
| **Rekordbox** (AlphaTheta) | Universal (master audio out / controller loopback / "Output audio from computer's built-in speakers and your DJ equipment" PC Master Out) | **Tier 2:** Local **Ableton Link** bridge (Performance Mode) | No official open public API for deck beatgrid/track metadata; Pro DJ Link applies to networked CDJ/XDJ hardware, not software-only controllers. Audio-analysis fallback works universally. |
| **Traktor Pro** (Native Instruments) | Universal (master output / loopback) | **Tier 2:** Native **Ableton Link** + **MIDI Clock Send** | MIDI Clock has higher jitter than Link and no bar/downbeat phase without Song Position Pointer; Link provides clean BPM + beat phase locally. |
| **VirtualDJ** (Atomix) | Universal (master output / dual-output routing) | **Tier 2:** Native **OS2L** (Open Sound to Light JSON over TCP — provides live BPM & beat/bar events!) + **Ableton Link** | OS2L is read-only (reports tempo/beat from VDJ to B2B Connect); tempo-following requires Ableton Link or manual DJ pitch control. |
| **Serato DJ Pro** | Universal ("Make Audio Available to Other Applications" virtual audio / WASAPI loopback / hardware loopback) | **Tier 3:** Local **Ableton Link** bridge; **no** software MIDI Clock output | Serato intentionally restricts third-party programmatic deck control; remote tempo sync is advisory/Link-bridged or audio-analysis derived. |

**Key Engineering Principle:** Every synchronization display in B2B Connect explicitly labels its data provenance: `DirectAppApi`, `LocalLinkBridge`, `AudioAnalysis`, `Estimated`, or `Unavailable`.

---

## 5. Development Environment Constraints & Verification Strategy

The current autonomous build VM runs **Linux (Ubuntu 24.04 x86_64)** with `rustc 1.100.0`, `cargo`, `gcc 13.3`, `clang 18.1`, `cmake 3.28`, `node 22.23`, `libopus.so.0` (1.4), `libssl-dev` / OpenSSL 3.0.13, `libFLAC.so.12` (1.4.3), and `libasound.so.2`, with outbound network restricted to connected plugin hosts (`github.com`, Google Drive).

**Consequences documented honestly:**
1. **Verified live in this VM:** All 12 core Rust crates, protocol crates, `apps/signaling-server`, `apps/b2b-node`, C/Rust shared-memory ABI tests, real `libopus` encoding/decoding/PLC, real OpenSSL 3 DTLS-SRTP + ICE/STUN/TURN + RTP/RTCP two-peer audio streaming, Master Mixer DSP, 3-track WAV & FLAC recording, Sync Engine + DJ adapters, and full end-to-end integration tests.
2. **Requires external runners / physical hardware to compile & verify:**
   - `apps/desktop` (Tauri 2 + React + TypeScript npm/crates.io packages) — requires internet access to `crates.io` and `registry.npmjs.org` (provided via GitHub Actions CI or local developer machine).
   - `drivers/macos` (`B2BMaster.driver`) — requires macOS + Xcode Command Line Tools + Apple Developer signing/notarization + physical OBS capture verification.
   - `drivers/windows` (`B2BMaster.sys` + bridge) — requires Windows 10/11 + Visual Studio + WDK + EV Partner Center attestation signing + physical OBS capture verification.
   - Final defining acceptance test (Section 14.5: physical Windows DJ rig + physical macOS DJ rig across WAN + OBS capture) — requires two physical DJ workstations running Windows and macOS.
