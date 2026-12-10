# B2B Connect — Developer & Build Guide

> **License:** CC BY 4.0

## 1. Repository Layout

```text
b2b-connect/
├── apps/
│   ├── desktop/          # Tauri 2 + React + TypeScript desktop UI
│   ├── signaling-server/ # Self-hostable Rust RFC 6455 WebSocket signaling server
│   ├── b2b-node/         # Shared session orchestrator library & headless CLI PoC
│   └── admin/            # Lightweight operator /healthz & /metrics viewer
├── crates/
│   ├── audio-codec/      # Real libopus 48 kHz stereo music encoder/decoder (FEC + PLC)
│   ├── audio-engine/     # Wait-free SPSC ring, sinc resampler, drift PI, metering, jitter buffer
│   ├── audio-capture/    # ALSA, Core Audio, WASAPI capture & setup diagnostics
│   ├── audio-playback/   # Smoothed independent remote monitor playback
│   ├── audio-mixer/      # 32-bit float stereo Master Mixer + opt-in lookahead limiter
│   ├── recording-engine/ # Non-blocking 3-track WAV/FLAC recorder + timeline manifest
│   ├── virtual-audio/    # Shared-memory B2B Master IPC + C11 ABI test + OBS status
│   ├── network-engine/   # OpenSSL 3 DTLS 1.2 use_srtp, RFC 3711 SRTP/SRTCP, ICE/STUN/TURN, RTP/RTCP, SDP
│   ├── session-manager/  # Account-free session lifecycle & RFC 6455 WS client
│   ├── sync-engine/      # Optional WAN clock offset, shared musical timeline, audio BPM detector
│   ├── dj-integrations/  # Mixxx script/bridge, VirtualDJ OS2L, MIDI Clock, Ableton Link local bridge
│   └── telemetry/        # Privacy-preserving local diagnostic ring buffer
├── drivers/
│   ├── shared/           # C11/C++17 lock-free ring header (`b2b_shm_ring.h`)
│   ├── macos/            # Core Audio HAL AudioServerPlugIn (`B2BMaster.driver`) + scripts
│   └── windows/          # WDM/PortCls/WaveRT driver (`B2BMaster.sys`) + user-mode bridge + scripts
├── protocols/            # MIT OR CC0-1.0 wire specs (audio, session, sync)
├── infrastructure/       # Hardened coturn, Docker Compose, Caddy WSS, systemd, Prometheus
├── tests/                # audio, networking, integration, and cross-platform QA suites
└── docs/                 # architecture, development, user-guide, installation, security
```

## 2. Building & Testing Core Workspace

### Linux (Ubuntu 24.04 / Debian 12+)
Prerequisites: `rustc`, `cargo`, `gcc`/`clang`, `libssl-dev`, `libopus-dev`, `libflac-dev`, `libasound2-dev`.
```bash
./scripts/verify_all.sh
```
Or directly:
```bash
cargo test --workspace
cargo run --bin b2b-node -- devices
```

### Running a Local Two-Peer CLI Demonstration
Terminal 1 (Signaling Server):
```bash
cargo run --bin b2b-signaling-server
```
Terminal 2 (DJ 1 Host):
```bash
cargo run --bin b2b-node -- host --signaling ws://127.0.0.1:8787/ws --dj "DJ Stockholm" --record-dir /tmp/b2b_rec
```
Terminal 3 (DJ 2 Guest):
```bash
cargo run --bin b2b-node -- join --signaling ws://127.0.0.1:8787/ws --room <ROOM-CODE> --dj "DJ Berlin"
```

## 3. Protocol Specifications (`protocols/*`, MIT OR CC0-1.0)
- **Session Protocol (`protocols/session-protocol`):** Strict bounded RFC 8259 JSON signaling over WebSockets (`v = 1`), max 64 KiB frame, unambiguous Base32 room codes (`XXXX-XXXX`), 256-bit random peer tokens.
- **Audio Protocol (`protocols/audio-protocol`):** 48 kHz stereo `f32`, Opus RTP `PT=111`, Performance / High Quality / Unstable Connection profiles.
- **Sync Protocol (`protocols/sync-protocol`):** 4-timestamp NTP `ClockPing`/`ClockPong` + `Timeline` snapshots carrying explicit `SyncProvenance` tags.
