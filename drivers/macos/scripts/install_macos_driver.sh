#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Installs B2BMaster.driver into /Library/Audio/Plug-Ins/HAL and reloads coreaudiod.
set -euo pipefail

DRIVER_SRC="${1:-$(dirname "$0")/../build/B2BMaster.driver}"
DEST="/Library/Audio/Plug-Ins/HAL/B2BMaster.driver"

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "ERROR: macOS virtual audio driver installer must be run on macOS." >&2
  exit 1
fi

if [[ ! -d "$DRIVER_SRC" ]]; then
  echo "ERROR: Built driver bundle not found at $DRIVER_SRC" >&2
  echo "Build first with: cmake -S drivers/macos -B drivers/macos/build && cmake --build drivers/macos/build" >&2
  exit 1
fi

echo "==> Installing B2B Master Core Audio HAL plug-in to $DEST"
echo "    (Administrator permission is required to register a system audio device.)"
sudo rm -rf "$DEST"
sudo cp -R "$DRIVER_SRC" "$DEST"
sudo chown -R root:wheel "$DEST"
sudo chmod -R 755 "$DEST"

echo "==> Reloading macOS Core Audio daemon (coreaudiod)..."
sudo killall -9 coreaudiod || true
sleep 2

"$(dirname "$0")/verify_macos_driver.sh"
