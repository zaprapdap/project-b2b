#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Bundle all Homebrew runtime dylibs (OpenSSL 3, libopus, libFLAC, libogg, and any
# transitive /opt/homebrew or /usr/local dependencies) directly inside
# `B2B Connect.app/Contents/Frameworks/`, rewrite Mach-O load commands to
# `@executable_path/../Frameworks` / `@loader_path`, re-sign inside-out for
# Apple Silicon & Intel macOS, and assert ZERO external Homebrew references.

set -euo pipefail

if [[ $# -ne 1 ]]; then
  echo "Usage: $0 <path/to/B2B Connect.app>" >&2
  exit 1
fi

APP_DIR="$1"
MACOS_DIR="$APP_DIR/Contents/MacOS"
FW_DIR="$APP_DIR/Contents/Frameworks"

if [[ ! -d "$MACOS_DIR" ]]; then
  echo "ERROR: Invalid macOS app bundle (missing Contents/MacOS): $APP_DIR" >&2
  exit 1
fi

mkdir -p "$FW_DIR"

BREW_PREFIX="$(brew --prefix)"
OPENSSL_PREFIX="$(brew --prefix openssl@3)"
OPUS_PREFIX="$(brew --prefix opus 2>/dev/null || echo "$BREW_PREFIX")"
FLAC_PREFIX="$(brew --prefix flac 2>/dev/null || echo "$BREW_PREFIX")"
OGG_PREFIX="$(brew --prefix libogg 2>/dev/null || echo "$BREW_PREFIX")"

copy_real_dylib() {
  local src="$1"
  local dest_name="${2:-$(basename "$src")}"
  local dest="$FW_DIR/$dest_name"
  if [[ ! -e "$src" ]]; then
    echo "ERROR: Required macOS dylib not found: $src" >&2
    exit 1
  fi
  if [[ ! -f "$dest" ]]; then
    cp -L "$src" "$dest"
    chmod 755 "$dest"
  fi
}

find_first_existing() {
  for p in "$@"; do
    if [[ -e "$p" ]]; then
      echo "$p"
      return 0
    fi
  done
  return 1
}

echo "==> Bundling macOS runtime libraries into $FW_DIR"

# 1. OpenSSL 3 (linked directly by openssl-sys / DTLS-SRTP)
copy_real_dylib "$OPENSSL_PREFIX/lib/libssl.3.dylib" "libssl.3.dylib"
copy_real_dylib "$OPENSSL_PREFIX/lib/libcrypto.3.dylib" "libcrypto.3.dylib"

# 2. libopus (dlopen'd at runtime for 48 kHz music & talkback Opus coding)
OPUS_LIB="$(find_first_existing \
  "$OPUS_PREFIX/lib/libopus.0.dylib" \
  "$BREW_PREFIX/lib/libopus.0.dylib" \
  "$OPUS_PREFIX/lib/libopus.dylib" \
  "$BREW_PREFIX/lib/libopus.dylib")"
copy_real_dylib "$OPUS_LIB" "libopus.0.dylib"
ln -sf "libopus.0.dylib" "$FW_DIR/libopus.dylib"

# 3. libFLAC + libogg (dlopen'd at runtime for optional 24-bit lossless FLAC recording)
FLAC_REAL="$(find_first_existing \
  "$FLAC_PREFIX/lib/libFLAC.14.dylib" \
  "$FLAC_PREFIX/lib/libFLAC.12.dylib" \
  "$FLAC_PREFIX/lib/libFLAC.10.dylib" \
  "$BREW_PREFIX/lib/libFLAC.14.dylib" \
  "$BREW_PREFIX/lib/libFLAC.12.dylib" \
  "$FLAC_PREFIX/lib/libFLAC.dylib" \
  "$BREW_PREFIX/lib/libFLAC.dylib")"
FLAC_FOUND_NAME="$(basename "$FLAC_REAL")"
FLAC_BASE="$(basename "$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$FLAC_REAL")")"
copy_real_dylib "$FLAC_REAL" "$FLAC_BASE"
if [[ "$FLAC_FOUND_NAME" != "$FLAC_BASE" ]]; then
  ln -sf "$FLAC_BASE" "$FW_DIR/$FLAC_FOUND_NAME"
fi
if [[ "$FLAC_BASE" != "libFLAC.dylib" ]]; then
  ln -sf "$FLAC_BASE" "$FW_DIR/libFLAC.dylib"
fi

OGG_LIB="$(find_first_existing \
  "$OGG_PREFIX/lib/libogg.0.dylib" \
  "$BREW_PREFIX/lib/libogg.0.dylib" \
  "$OGG_PREFIX/lib/libogg.dylib" \
  "$BREW_PREFIX/lib/libogg.dylib")"
copy_real_dylib "$OGG_LIB" "libogg.0.dylib"
ln -sf "libogg.0.dylib" "$FW_DIR/libogg.dylib"

# 4. Recursively collect any remaining transitive /opt/homebrew or /usr/local dependencies
# referenced by executables in Contents/MacOS or dylibs in Contents/Frameworks.
collect_pass() {
  local added=0
  local targets=()
  while IFS= read -r f; do
    targets+=("$f")
  done < <(find "$MACOS_DIR" "$FW_DIR" -maxdepth 1 -type f ! -type l)

  for bin in "${targets[@]}"; do
    while IFS= read -r dep; do
      [[ -z "$dep" ]] && continue
      local base
      base="$(basename "$dep")"
      if [[ ! -e "$FW_DIR/$base" ]]; then
        if [[ -e "$dep" ]]; then
          echo "   + Transitive dylib: $dep -> Contents/Frameworks/$base"
          cp -L "$dep" "$FW_DIR/$base"
          chmod 755 "$FW_DIR/$base"
          added=1
        else
          echo "ERROR: Referenced non-system dylib does not exist on disk: $dep (from $bin)" >&2
          exit 1
        fi
      fi
    done < <(otool -L "$bin" | tail -n +2 | awk '{print $1}' | grep -E '^(/opt/homebrew/|/usr/local/)' || true)
  done
  return "$added"
}

for _ in 1 2 3 4 5; do
  if collect_pass; then
    break
  fi
done

# 5. Rewrite Mach-O install names & load commands in Contents/Frameworks/*.dylib
echo "==> Rewriting Mach-O install names in Contents/Frameworks/"
while IFS= read -r dylib; do
  base="$(basename "$dylib")"
  install_name_tool -id "@rpath/$base" "$dylib"
  while IFS= read -r dep; do
    [[ -z "$dep" ]] && continue
    dep_base="$(basename "$dep")"
    install_name_tool -change "$dep" "@loader_path/$dep_base" "$dylib"
  done < <(otool -L "$dylib" | tail -n +2 | awk '{print $1}' | grep -E '^(/opt/homebrew/|/usr/local/)' || true)
done < <(find "$FW_DIR" -maxdepth 1 -type f -name '*.dylib')

# 6. Rewrite Mach-O load commands in Contents/MacOS/*
echo "==> Rewriting Mach-O load commands in Contents/MacOS/"
while IFS= read -r exe; do
  if ! otool -l "$exe" | grep -q '@executable_path/../Frameworks'; then
    install_name_tool -add_rpath "@executable_path/../Frameworks" "$exe" 2>/dev/null || true
  fi
  while IFS= read -r dep; do
    [[ -z "$dep" ]] && continue
    dep_base="$(basename "$dep")"
    install_name_tool -change "$dep" "@executable_path/../Frameworks/$dep_base" "$exe"
  done < <(otool -L "$exe" | tail -n +2 | awk '{print $1}' | grep -E '^(/opt/homebrew/|/usr/local/)' || true)
done < <(find "$MACOS_DIR" -maxdepth 1 -type f)

# 7. Ad-hoc re-sign STRICTLY inside-out (mandatory on Apple Silicon after install_name_tool edits).
# Never pass `--deep` with `--entitlements` (Apple deprecated `--deep` signing because it stamps
# app entitlements onto `.dylib`s). Sign dylibs without entitlements, then sign the app bundle
# with `entitlements.plist` so Core Audio input & Ableton Link local network permissions stay intact!
echo "==> Ad-hoc re-signing bundled frameworks and application inside-out"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ENTITLEMENTS_FILE="${B2B_MACOS_ENTITLEMENTS:-$SCRIPT_DIR/../apps/desktop/src-tauri/entitlements.plist}"
if [[ ! -f "$ENTITLEMENTS_FILE" ]]; then
  echo "ERROR: macOS entitlements.plist not found at: $ENTITLEMENTS_FILE" >&2
  exit 1
fi
echo "   Using entitlements: $ENTITLEMENTS_FILE"
while IFS= read -r dylib; do
  codesign --force --sign - "$dylib"
done < <(find "$FW_DIR" -maxdepth 1 -type f -name '*.dylib')
codesign --force --sign - --entitlements "$ENTITLEMENTS_FILE" "$APP_DIR"

# 8. Strict Verification Gate: fail immediately if ANY Homebrew / /usr/local ref survives or codesign fails!
echo "==> Verifying zero external Homebrew / /usr/local dylib references & code signature"
LEAKS=0
while IFS= read -r bin; do
  BAD="$(otool -L "$bin" | tail -n +2 | awk '{print $1}' | grep -E '^(/opt/homebrew/|/usr/local/)' || true)"
  if [[ -n "$BAD" ]]; then
    echo "ERROR: External non-system dylib reference remains in $bin:" >&2
    echo "$BAD" >&2
    LEAKS=1
  fi
done < <(find "$MACOS_DIR" "$FW_DIR" -maxdepth 1 -type f)

if [[ "$LEAKS" -ne 0 ]]; then
  echo "FAILED: macOS bundle is NOT self-contained!" >&2
  exit 1
fi

for req in libssl.3.dylib libcrypto.3.dylib libopus.0.dylib libFLAC.dylib libogg.0.dylib; do
  if [[ ! -e "$FW_DIR/$req" ]]; then
    echo "ERROR: Required runtime library missing from Contents/Frameworks/: $req" >&2
    exit 1
  fi
done

codesign --verify --deep --strict --verbose=2 "$APP_DIR"

echo "==> SUCCESS: $APP_DIR is 100% self-contained (zero Homebrew dependencies, strict codesign verified)!"
ls -lh "$FW_DIR"
