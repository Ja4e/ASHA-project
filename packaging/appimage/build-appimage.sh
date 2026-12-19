#!/usr/bin/env bash
# Build the AppImage. Requires: linuxdeploy (or $LINUXDEPLOY) and an
# AppDir assembled by packaging/build-appdir.sh.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
DIST="${DIST_DIR:-$ROOT/dist}"
APPDIR="$DIST/AppDir"
OUTPUT="$DIST"
VERSION="$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$ROOT/asha-rust/Cargo.toml" | head -n1)"
[ -n "$VERSION" ] || { echo "could not read workspace version" >&2; exit 1; }
LINUXDEPLOY="${LINUXDEPLOY:-linuxdeploy}"
mkdir -p "$OUTPUT"
if [ ! -x "$APPDIR/AppRun" ]; then
  echo "AppDir missing; run packaging/build-appdir.sh first" >&2; exit 1
fi
if ! command -v "$LINUXDEPLOY" >/dev/null 2>&1 && [ ! -x "$LINUXDEPLOY" ]; then
  echo "linuxdeploy not found (set LINUXDEPLOY or install linuxdeploy)" >&2; exit 1
fi
OUTFILE="$DIST/ASHA_Manager-${VERSION}-x86_64.AppImage"
# Current linuxdeploy-plugin-appimage takes the full output filename via
# LDAI_OUTPUT; keep OUTPUT for older releases of the plugin.
export VERSION LINUXDEPLOY_OUTPUT_VERSION="$VERSION"
export OUTPUT="$OUTFILE"
export LDAI_OUTPUT="$OUTFILE"
"$LINUXDEPLOY" --appdir "$APPDIR" --output appimage
if [ ! -f "$OUTFILE" ]; then
  echo "AppImage output missing: $OUTFILE" >&2
  ls -l "$OUTPUT" >&2 || true
  exit 1
fi
