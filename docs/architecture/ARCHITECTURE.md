# B2B Connect — System Architecture

> **Document License:** CC BY 4.0  
> **Phase:** Phase 1 — Research and Architecture  
> **Version:** 1.0

## 1. Architectural Goals & Principles

B2B Connect is a **distributed real-time audio collaboration platform** that bridges independent DJ booths over the Internet without replacing DJ software.

1. **Real-Time Audio Isolation:** Audio capture, mixing, encoding, decoding, virtual device feeding, and playback execute on dedicated OS threads completely decoupled from the UI WebView, network signaling, and disk I/O. If the UI freezes or crashes, audio continues uninterrupted.
2. **Zero-Allocation Callback Safety:** Audio callbacks never allocate heap memory, acquire blocking mutexes, execute syscalls/network I/O, or touch disk. Cross-thread communication uses preallocated lock-free Single-Producer Single-Consumer (SPSC) ring buffers and atomic parameters.
3. **Universal Compatibility First:** Every core feature works using standard stereo audio capture without requiring proprietary DJ application integrations.
4. **No Boomerang Local Audio:** When DJ 1 hosts the Master Mixer, DJ 1's local audio routes directly into local monitoring, the local Master Mixer, and outbound network TX—never round-tripping through the Internet back into DJ 1's own mixer.
5. **Security by Default:** All media is encrypted end-to-end with DTLS-SRTP (`SRTP_AES128_CM_SHA1_80`) verified against SDP certificate fingerprints; signaling uses WSS/TLS with ephemeral cryptographically random room codes and time-limited session tokens; zero DJ library scanning or hidden recording.

---

## 2. High-Level System Topology

```mermaid
flowchart LR
    subgraph DJ1["DJ 1 Booth (Master Host — e.g. Stockholm, Windows)"]
        App1["DJ Software A\n(Rekordbox / Serato / Mixxx / ...)"] --> Cap1["Audio Capture\n(WASAPI / Core Audio / ALSA)"]
        Cap1 --> Src1["48kHz f32 Resampler\n& Channel Extractor"]
        Src1 --> Mon1["Local Monitor Mix\n(DJ 1 + Remote Gain)"]
        Src1 --> Enc1["Opus Encoder\n(48kHz Stereo Music)"]
        Src1 --> Mix["Master Mixer Engine\n(32-bit float DSP)"]
        Net1["WebRTC Transport\n(ICE/STUN/TURN + DTLS-SRTP)"] <-->|"Encrypted Opus RTP\n+ Control/Sync"| WAN(("Internet / coturn TURN"))
        Net1 --> JB1["Adaptive Jitter Buffer\n+ Opus Decoder + PLC"]
        JB1 --> Mon1
        JB1 --> Mix
        Mon1 --> Play1["Headphones / Booth Output"]
        Mix --> Shm["Shared-Memory Ring Buffer\n(b2b_shm_ring.h)"]
        Shm --> VDev["Virtual Audio Device\n'B2B Master'"]
        VDev --> OBS["OBS Studio / Streamlabs\n/ DAW"]
        Src1 -.->|"Track 1 (Lock-Free Ring)"| Rec["Multitrack Recorder\n(WAV / FLAC Disk Thread)"]
        JB1 -.->|"Track 2 (Lock-Free Ring)"| Rec
        Mix -.->|"Track 3 (Lock-Free Ring)"| Rec
    end

    subgraph Sig["Self-Hostable Infrastructure"]
        SigSrv["Signaling Server\n(WSS + Ephemeral Rooms\n+ TURN Cred Minter)"]
        Coturn["coturn STUN/TURN\n(RFC 8489 / 8656)"]
    end

    subgraph DJ2["DJ 2 Booth (Guest — e.g. Berlin, macOS)"]
        App2["DJ Software B\n(Traktor / VirtualDJ / ...)"] --> Cap2["Audio Capture\n(Core Audio / Process Tap)"]
        Cap2 --> Enc2["Opus Encoder"]
        Enc2 --> Net2["WebRTC Transport\n(ICE/STUN/TURN + DTLS-SRTP)"]
        Net2 <-->|"Encrypted Opus RTP\n+ Control/Sync"| WAN
        Net2 --> JB2["Adaptive Jitter Buffer\n+ Opus Decoder + PLC"]
        JB2 --> Mon2["Local Monitor Mix\n(Independent Remote Volume)"]
        Cap2 --> Mon2
        Mon2 --> Play2["Headphones / Booth Output"]
    end

    Net1 -.->|"SDP / ICE / Room Control (WSS)"| SigSrv
    Net2 -.->|"SDP / ICE / Room Control (WSS)"| SigSrv
    WAN <--> Coturn
```

---

## 3. Repository & Component Architecture

| Component | Path | License | Responsibility |
| :--- | :--- | :--- | :--- |
| **Session Protocol** | `protocols/session-protocol` | MIT / CC0 | Signaling wire frames, SDP/ICE payloads, room lifecycle, TURN credentials, error codes |
| **Audio Protocol** | `protocols/audio-protocol` | MIT / CC0 | Audio quality profiles, RTP/Opus framing definitions, metering snapshots, stream capabilities |
| **Sync Protocol** | `protocols/sync-protocol` | MIT / CC0 | Clock ping/pong offset frames, musical timeline state, BPM/beat-phase messages, source provenance |
| **Audio Codec** | `crates/audio-codec` | GPL-3.0+ | Safe Rust FFI to `libopus`, quality profiles, dynamic bitrate control, in-band FEC, PLC |
| **Audio Engine** | `crates/audio-engine` | GPL-3.0+ | Lock-free SPSC ring buffers, windowed-sinc resampler + clock drift compensator, channel router, metering, adaptive jitter buffer |
| **Audio Capture** | `crates/audio-capture` | GPL-3.0+ | OS audio input/loopback enumeration & capture (WASAPI, Core Audio, ALSA), exclusive-lock & silence diagnostics |
| **Audio Playback** | `crates/audio-playback` | GPL-3.0+ | OS audio monitoring output & device-loss recovery |
| **Audio Mixer** | `crates/audio-mixer` | GPL-3.0+ | 32-bit float stereo master mixer: per-DJ smoothed gain, mute, solo, L/R metering, clipping detection, opt-in lookahead true-peak limiter |
| **Network Engine** | `crates/network-engine` | GPL-3.0+ | RFC 5389/8489 STUN, RFC 8445 ICE, RFC 8656 TURN client, OpenSSL 3 DTLS 1.2 `use_srtp`, RFC 3711 SRTP/SRTCP, RFC 3550 RTP/RTCP, SDP, adaptive bitrate, ICE restart |
| **Session Manager** | `crates/session-manager` | GPL-3.0+ | Account-free room creation/joining, CSPRNG room codes, invitation links, RFC 6455 WS/WSS signaling client, reconnect state machine |
| **Recording Engine** | `crates/recording-engine` | GPL-3.0+ | Non-blocking 3-track recorder (DJ 1, DJ 2, Master), crash-recoverable WAV (IEEE float & 24-bit PCM + BWF metadata), lossless FLAC via `libFLAC`, timeline manifest JSON |
| **Virtual Audio** | `crates/virtual-audio` | GPL-3.0+ | Cross-platform shared-memory SPSC ring transport (`B2B_SHM_MAGIC`), C-ABI parity with `drivers/shared/b2b_shm_ring.h`, device availability & health probes |
| **Sync Engine** | `crates/sync-engine` | GPL-3.0+ | Independent optional musical timeline, NTP-style WAN clock offset filter, Master/Follower roles, real-time audio BPM/beat onset detector |
| **DJ Integrations** | `crates/dj-integrations` | GPL-3.0+ | Modular `DjAdapter` trait: Mixxx MIDI/controller bridge, VirtualDJ OS2L TCP client, Ableton Link local bridge interface, Traktor MIDI clock parser, audio-analysis fallback |
| **Telemetry** | `crates/telemetry` | GPL-3.0+ | Privacy-preserving local diagnostic ring buffer & structured metrics (zero PII, zero music library access, no hidden uploads) |
| **Signaling Server** | `apps/signaling-server` | GPL-3.0+ | Lightweight self-hostable Rust WebSocket/WSS signaling server, in-memory TTL room registry, per-IP token-bucket rate limiter, `coturn` HMAC-SHA1 credential minter |
| **Headless Node / PoC CLI** | `apps/b2b-node` | GPL-3.0+ | Command-line B2B peer & master host for Phase 2/3 proof-of-concept, automated integration testing, and future headless broadcast servers |
| **Desktop App** | `apps/desktop` | GPL-3.0+ | Tauri 2 + React + TypeScript desktop UI with 5 main areas, 6-step Audio Setup Wizard, live Master Mixer, livestream status, and settings |
| **Virtual Audio Drivers** | `drivers/macos`, `drivers/windows`, `drivers/shared` | GPL-3.0+ (shared header MIT/GPL-3.0+) | Native `B2B Master` virtual stereo audio devices for macOS (`AudioServerPlugIn`) and Windows (`WaveRT/PortCls` + bridge) |

---

## 4. Threading Model & Real-Time Audio Safety

```mermaid
flowchart TD
    UI["UI Thread (WebView / React)\n~30-60 Hz meter updates via Tauri IPC Channel\nNever blocks audio"]
    CTRL["Control / Signaling Runtime\nWSS Session Manager, ICE/SDP, Sync Engine"]
    NET["Network Media Thread\nUDP Socket Poll, STUN/ICE/TURN, DTLS-SRTP,\nRTP/RTCP, Opus Encode/Decode"]
    RT_IN["RT Audio Capture Callback\nOS High-Priority Thread\nNO alloc / NO mutex / NO I/O"]
    RT_MIX["RT Audio Process & Playback Callback\nOS High-Priority Thread\nMaster Mixer + Monitor Mix + Limiter"]
    VDEV["Virtual Audio Driver Process\n(coreaudiod / B2BMaster.sys)\nReads Shared Memory Ring"]
    DISK["Recording Disk I/O Thread\nDrains 3 Lock-Free Rings -> WAV/FLAC\nPeriodic Header Flush"]

    RT_IN -->|"Lock-Free SPSC Ring (f32)"| RT_MIX
    RT_IN -->|"Lock-Free SPSC Ring (f32)"| NET
    NET -->|"Jitter Buffer -> Lock-Free SPSC Ring"| RT_MIX
    RT_MIX -->|"Shared-Memory SPSC Ring (b2b_shm_ring.h)"| VDEV
    RT_MIX -->|"3x Lock-Free SPSC Rings (DJ1, DJ2, Master)"| DISK
    RT_MIX -.->|"Atomic Meter Snapshots (Relaxed)"| UI
    UI -.->|"Atomic Parameter Updates (Gain/Mute/Solo)"| RT_MIX
    CTRL <-->|"Command Queue"| NET
```

### Real-Time Safety Contract
Every function invoked on `RT_IN` or `RT_MIX` obeys strict hard-real-time invariants:
- **Zero heap allocations** (`Vec::push`, `Box::new`, `String` formatting forbidden after stream startup).
- **Zero blocking locks** (`Mutex::lock`, `RwLock::write`, condition variables forbidden). Parameter updates (gain, mute, solo, limiter enable) use `AtomicU32` (bit-cast `f32`) / `AtomicBool` with `Ordering::Relaxed` and per-sample linear ramping (5 ms smoothing constant) to prevent zipper noise.
- **Zero syscalls or disk/network calls** inside audio callbacks.

---

## 5. Audio Format, Latency Budget, Buffer Sizes, and Clock Synchronization

### 5.1 Internal Audio Standard
- **Sample Rate:** `48,000 Hz` fixed internal processing clock (matches Opus native clock and OBS/broadcast standard).
- **Sample Format:** `32-bit IEEE 754 floating-point` (`f32`), interleaved stereo (`[L0, R0, L1, R1, ...]`).
- **Headroom:** Mixing operates in unbounded `f32` space; clipping warning triggers at `>= 0.0 dBFS` (`|sample| >= 1.0`). Optional brickwall lookahead soft-limiter engages cleanly at `-0.3 dBFS` ceiling only when enabled by the host.

### 5.2 End-to-End Latency Budget (Typical Inter-City Fiber/Cable Connection)

> **Important Distinction (Section 9.2):** Network Round-Trip Time (`RTT`) is **not** audible one-way latency. B2B Connect always reports `RTT`, `Estimated One-Way Network Delay (≈ RTT/2)`, and `Total Audio Pipeline Latency` separately.

| Stage | Performance Profile (160 kbps) | High Quality Profile (320 kbps) | Unstable Profile (Adaptive 96–128 kbps) |
| :--- | :--- | :--- | :--- |
| Local Capture Buffer (256 frames @ 48 kHz) | 5.3 ms | 5.3 ms | 10.7 ms (512 frames) |
| Opus Frame + Algorithmic Lookahead (20 ms + 6.5 ms) | 26.5 ms (or 16.5 ms @ 10 ms frame) | 26.5 ms | 26.5 ms |
| One-Way Network Propagation (e.g. Stockholm ↔ Berlin) | ~12–20 ms | ~12–20 ms | ~20–60 ms |
| Adaptive Jitter Buffer (target depth) | 20–40 ms | 30–50 ms | 60–140 ms |
| Remote Playback Buffer (256 frames @ 48 kHz) | 5.3 ms | 5.3 ms | 10.7 ms |
| **Estimated One-Way Audible Latency** | **~69–97 ms** | **~79–107 ms** | **~128–248 ms** |

### 5.3 Audio Clock Drift Compensation
Two computers have independent quartz crystal oscillators (typical tolerance ±50 ppm, worst-case ±150 ppm = ~7.2 samples/sec at 48 kHz). Over a 2-hour DJ set, uncorrected drift accumulates ~52,000 samples (>1 second) of buffer overrun or underrun!

**B2B Connect's Clock Drift Mitigation:**
1. The **Master Host's output/virtual clock** is the reference timeline.
2. Each incoming remote stream tracks a PI (Proportional-Integral) controller observing the smoothed fill level of its adaptive jitter/playout ring buffer relative to the target fill setpoint.
3. Rather than dropping or duplicating raw samples (which produces audible clicks), the engine feeds a fractional pitch-imperceptible ratio adjustment (`1.0 ± 0.0015`, well below the ~0.006 JND pitch perception threshold) into our polyphase windowed-sinc resampler (`crates/audio-engine/src/resampler.rs`), smoothly keeping buffer fill centered indefinitely across multi-hour sets.

---

## 6. Master Mixer & Virtual Audio Device IPC Architecture

### 6.1 Master Mixer Topology
- **Inputs:** Channel 0 (`DJ 1 Local`), Channel 1 (`DJ 2 Remote`), extensible to Channel `N`.
- **Per-Channel Controls:** Gain (`-∞` to `+12 dB`), Mute, Solo, L/R Balance, pre-fader & post-fader L/R RMS + Peak + Clip meters.
- **Solo Logic:** If any channel has `solo == true`, all non-soloed channels are smoothly attenuated to `0.0` (solo overrides mute on the soloed channel).
- **Master Bus:** Master gain (`-∞` to `+12 dB`), master mute, optional true-peak lookahead limiter (`-0.3 dBFS` ceiling, 2 ms lookahead, 50 ms release), master L/R RMS + Peak + Clip meters.
- **Outputs:**
  1. **B2B Master Virtual Audio Device** (`drivers/shared/b2b_shm_ring.h` shared-memory ring buffer).
  2. **Master Recording Ring** (Track 3 of Multitrack Recorder).
  3. **Optional Hardware Master Monitor Output** (if user chooses a physical monitor bus).

### 6.2 Shared-Memory Virtual Audio ABI (`b2b_shm_ring.h`)
A single versioned C11 header (`drivers/shared/b2b_shm_ring.h`) defines the exact binary layout mapped into shared memory (`B2BMasterAudioShmV1`):
- `magic: u32 = 0x4232424D` (`"B2BM"`)
- `version: u32 = 1`
- `sample_rate: u32 = 48000`
- `channels: u32 = 2`
- `capacity_frames: u32 = 16384` (power of two, ~341 ms safety headroom at 48 kHz)
- `producer_epoch: AtomicU64` (incremented on engine start/restart or wake recovery)
- `producer_heartbeat_ns: AtomicU64` (monotonic timestamp; driver outputs clean silence if producer stalls >250 ms)
- `write_index: AtomicU64` (total stereo frames written, monotonically increasing, cache-line padded)
- `read_index: AtomicU64` (total stereo frames consumed by driver, cache-line padded)
- `underrun_count: AtomicU64`, `overrun_count: AtomicU64`
- `samples: [f32; capacity_frames * 2]` (interleaved stereo 32-bit float)

Because both `crates/virtual-audio` (Rust) and `drivers/macos` / `drivers/windows` (C/C++) share this exact ABI (verified by automated Rust↔C binary ABI tests), the virtual driver remains tiny, deterministic, and completely free of DSP/networking complexity.

---

## 7. Multitrack Recording & Timeline Alignment

Recording writes three synchronized files per session into `<recordings_dir>/session_<timestamp>_<room_code>/`:
- `track_01_dj1.{wav|flac}` — DJ 1 dry stereo feed (48 kHz)
- `track_02_dj2.{wav|flac}` — DJ 2 remote stereo feed (48 kHz)
- `track_03_master.{wav|flac}` — Combined B2B Master stereo output (48 kHz)
- `session_manifest.json` — Common timeline metadata

**Honest Timestamp Alignment (Section 8.2):**
All three tracks advance sample-locked to the Master Host's recording frame counter (`frame_0 .. frame_N`), guaranteeing zero relative drift when dragged onto a DAW timeline (Reaper, Ableton, Audacity). Because DJ 2's stream arrives over the Internet after encoding + propagation + jitter buffering, the manifest explicitly records:
- `host_utc_start_rfc3339`: Wallclock start time of frame 0.
- `dj2_estimated_capture_offset_ms`: Estimated capture-to-mix offset computed from RTCP SR NTP timestamps and WAN clock-offset measurements, along with `offset_confidence_ms` (error bound). We never pretend packet arrival time equals remote acoustic capture time.

**Crash Recovery:** WAV files flush RIFF/data chunk sizes to disk every 1.0 second on the dedicated disk thread (`sync_data()` / seek-back header update), so even an abrupt power loss leaves valid, playable audio up to the last second.

---

## 8. Network, Signaling, and Reconnection Architecture

1. **Signaling (`apps/signaling-server`):** Account-free WebSocket (`ws://` / `wss://`) server managing ephemeral rooms (default 6-hour max TTL, idle expiry 30 min). Generates 8-character unambiguous room codes (`ABCD-EFGH`, ~40 bits entropy) plus separate 256-bit temporary session tokens (`peer_token`) so knowing a room code alone cannot spoof an existing participant. Mints time-limited `coturn` REST credentials (`HMAC-SHA1(expiry:room_id, secret)`).
2. **ICE / STUN / TURN:** Clients gather host interfaces, query STUN for server-reflexive candidates, and allocate TURN relay candidates when configured. Connectivity checks follow RFC 8445 priority ordering (Direct Host → Direct SRFLX → TURN Relay).
3. **DTLS-SRTP:** Upon ICE nomination, peers execute an OpenSSL DTLS 1.2 handshake with `use_srtp` (`SRTP_AES128_CM_SHA1_80`). Each peer verifies the remote X.509 certificate's SHA-256 fingerprint against the SDP `a=fingerprint` exchanged over authenticated signaling before accepting media keys.
4. **Reconnection & Recovery:**
   - Media packet timeout (>2 s) or ICE consent failure triggers automatic **ICE Restart** with fresh `ufrag`/`pwd` over the signaling channel (with automatic WebSocket exponential backoff reconnect).
   - If direct connectivity fails after restart, priority shifts immediately to TURN relay allocation.
   - The UI displays an explicit connection state (`Connected`, `Degraded`, `Reconnecting`, `Audio Device Lost`)—never silent unexplained audio failure.

---

## 9. Optional Synchronization Engine Architecture

The Sync Engine (`crates/sync-engine`) operates on an encrypted low-overhead control channel completely decoupled from audio transport:
- **Off by default or toggleable anytime:** Disabling sync has zero effect on audio streaming or mixing.
- **Clock Offset Estimation:** Periodic `SyncPing` / `SyncPong` exchanges measure RTT and relative monotonic clock offset `(t2 - t1 + t3 - t4) / 2`, filtered with a sliding-window minimum-RTT selector (rejecting asymmetric congestion spikes).
- **Musical Timeline:** Broadcasts `{ bpm, beat_phase, bar_position, quantum, playing, source_timestamp_us, clock_quality, confidence, provenance }` at 5 Hz and immediately on tempo/transport changes.
- **Provenance Transparency:** Every BPM readout is tagged as `DirectAppApi` (e.g. Mixxx script / VDJ OS2L), `LocalLinkBridge` (Ableton Link), `AudioAnalysis` (onset-flux autocorrelation estimator), `Estimated`, or `Unavailable`.

---

## 10. Security Boundary Summary

See [SECURITY.md](../../SECURITY.md) for the complete Threat Model. Key boundaries:
- Media plane: Mandatory DTLS 1.2 + SRTP AES-128-CM + HMAC-SHA1-80 + SDP fingerprint pinning + 64-packet SRTP replay protection.
- Signaling plane: Mandatory TLS (`wss://`) in production, input size caps (64 KiB max frame), per-IP token-bucket rate limiting, no persistent user PII.
- Privacy plane: Audio capture operates strictly on the user-selected input device; recording requires explicit manual activation with persistent red indicator; zero filesystem scanning of music libraries.
