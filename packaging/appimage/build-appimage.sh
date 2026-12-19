#!/usr/bin/env bash
# Build the AppImage. Requires: linuxdeploy (downloads the AppRun
# runtime itself) and an AppDir assembled by build-all.sh.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
APPDIR="$ROOT/dist/AppDir"
OUTPUT="$ROOT/dist"
mkdir -p "$OUTPUT"
if [ ! -x "$APPDIR/AppRun" ]; then
  echo "AppDir missing; run packaging/build-all.sh first" >&2; exit 1
fi
export VERSION=0.0.1
export OUTPUT
linuxdeploy --appdir "$APPDIR" --output appimage
