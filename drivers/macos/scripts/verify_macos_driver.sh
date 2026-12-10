#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Verifies that "B2B Master" is visible as a live macOS Core Audio device.
set -euo pipefail

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "ERROR: Verification must run on macOS." >&2
  exit 1
fi

if system_profiler SPAudioDataType | grep -q "B2B Master"; then
  echo "SUCCESS: 'B2B Master' virtual audio device is registered and visible to macOS and OBS Studio."
  exit 0
else
  echo "WARNING: 'B2B Master' not detected in system_profiler SPAudioDataType." >&2
  echo "Check Console.app for coreaudiod messages or verify Apple Developer ID code signing." >&2
  exit 1
fi
