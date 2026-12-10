#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Cleanly removes B2BMaster.driver and reloads coreaudiod.
set -euo pipefail

DEST="/Library/Audio/Plug-Ins/HAL/B2BMaster.driver"

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "ERROR: Must be run on macOS." >&2
  exit 1
fi

if [[ -d "$DEST" ]]; then
  echo "==> Removing $DEST..."
  sudo rm -rf "$DEST"
  sudo killall -9 coreaudiod || true
  sleep 2
  echo "==> B2B Master virtual audio device uninstalled cleanly."
else
  echo "B2B Master driver is not currently installed at $DEST."
fi
