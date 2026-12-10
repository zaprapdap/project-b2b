#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Signs and notarizes B2BMaster.driver and builds a signed macOS .pkg installer.
# Requires official Apple Developer ID certificates; never bypasses macOS security.
set -euo pipefail

DRIVER_BUNDLE="${1:-drivers/macos/build/B2BMaster.driver}"
APP_SIGN_ID="${APPLE_DEVELOPER_ID_APP:?Set APPLE_DEVELOPER_ID_APP (e.g. 'Developer ID Application: ...')}"
PKG_SIGN_ID="${APPLE_DEVELOPER_ID_INSTALLER:?Set APPLE_DEVELOPER_ID_INSTALLER (e.g. 'Developer ID Installer: ...')}"
NOTARY_PROFILE="${APPLE_NOTARY_PROFILE:?Set APPLE_NOTARY_PROFILE configured via xcrun notarytool store-credentials}"
OUT_PKG="${2:-drivers/macos/build/B2BMaster-macOS.pkg}"

codesign --force --deep --timestamp --options runtime --sign "$APP_SIGN_ID" "$DRIVER_BUNDLE"
codesign --verify --deep --strict --verbose=2 "$DRIVER_BUNDLE"

pkgbuild \
  --component "$DRIVER_BUNDLE" \
  --install-location "/Library/Audio/Plug-Ins/HAL" \
  --identifier "org.b2bconnect.driver.B2BMaster.pkg" \
  --version "0.1.0" \
  --sign "$PKG_SIGN_ID" \
  "$OUT_PKG"

xcrun notarytool submit "$OUT_PKG" --keychain-profile "$NOTARY_PROFILE" --wait
xcrun stapler staple "$OUT_PKG"
echo "Signed and notarized macOS driver installer created: $OUT_PKG"
