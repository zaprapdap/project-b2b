#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Repeatable B2B Connect QA & Verification Script
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT_DIR"

echo "==> 1. Validating JSON manifests and SBOM..."
jq empty \
  SBOM.spdx.json \
  apps/desktop/package.json \
  apps/desktop/tsconfig.json \
  apps/desktop/src-tauri/tauri.conf.json \
  apps/desktop/src-tauri/tauri.windows.conf.json \
  apps/desktop/src-tauri/capabilities/default.json

echo "==> 2. Validating shell scripts..."
bash -n drivers/macos/scripts/*.sh scripts/verify_all.sh scripts/bundle_macos_frameworks.sh

echo "==> 3. Running complete Rust workspace test suite (audio, Opus, DTLS-SRTP, ICE/TURN, mixer, WAV/FLAC, C11 ABI, sync, e2e)..."
cargo test --workspace

echo "==> 4. Building release binaries (b2b-signaling-server & b2b-node)..."
cargo build --release --bin b2b-signaling-server --bin b2b-node

echo "==> 5. Running b2b-node hardware/codec smoke check..."
./target/release/b2b-node devices

echo "==> ALL LOCAL VERIFICATION CHECKS PASSED."
