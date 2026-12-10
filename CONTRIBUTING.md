# Contributing to B2B Connect

Thank you for helping make remote B2B DJing open, reliable, and accessible to everyone!

## Licensing

By contributing to B2B Connect, you agree that your contributions are licensed under the license governing the area of the repository you modify:
- `apps/`, `crates/`, `drivers/`, `scripts/`: **GNU General Public License v3.0 or later (`GPL-3.0-or-later`)**
- `protocols/`: **MIT OR CC0-1.0**
- `docs/`: **CC BY 4.0**
- `drivers/shared/b2b_shm_ring.h`: **MIT OR GPL-3.0-or-later**

Never copy third-party code without verifying GPL-3.0-or-later compatibility and updating `THIRD_PARTY_LICENSES.md` and `SBOM.spdx.json`.

## Real-Time Audio Engineering Rules

Changes touching `crates/audio-engine`, `crates/audio-mixer`, `crates/audio-capture`, `crates/audio-playback`, `crates/virtual-audio`, or `drivers/` MUST obey:
1. No heap allocations inside audio callbacks.
2. No blocking locks (`Mutex`, `RwLock`, I/O) on real-time threads.
3. All DSP changes must include unit tests covering stereo ordering, NaN/Inf safety, clipping behavior, and buffer boundary edge cases.

## Development Workflow

1. Fork or create a feature branch from `main`.
2. Run the full workspace test suite:
   ```bash
   cargo test --workspace
   ```
3. Update `DEVELOPMENT_STATUS.md` and `CHANGELOG.md` for user-visible or architectural milestones.
4. Keep pull requests focused, small, and honest about platform testing coverage (Linux / macOS / Windows).
