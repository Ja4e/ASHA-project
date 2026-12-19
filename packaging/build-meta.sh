#!/usr/bin/env bash
# Build the desktop/AppStream metadata + icon bundle:
# <dist>/ASHA_Manager_<ver>_metadata.tar.gz
# Contains the freedesktop launcher, AppStream metainfo and the full
# /assets/icons/hicolor theme so repackagers can install them together.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DIST="${DIST_DIR:-$ROOT/dist}"
VERSION="$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$ROOT/asha-rust/Cargo.toml" | head -n1)"
[ -n "$VERSION" ] || { echo "could not read workspace version" >&2; exit 1; }
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
mkdir -p "$STAGE/meta" "$STAGE/icons"
install -m 0644 "$ROOT/packaging/meta/asha-manager.desktop" "$STAGE/meta/asha-manager.desktop"
install -m 0644 "$ROOT/packaging/meta/appdata.xml" \
  "$STAGE/meta/io.github.ja4e.asha-manager.appdata.xml"
install -m 0644 "$ROOT/packaging/appimage/asha-manager.desktop" "$STAGE/meta/asha-manager-appimage.desktop"
cp -r "$ROOT/assets/icons/hicolor" "$STAGE/icons/hicolor"
install -m 0644 "$ROOT/assets/icons/hicolor/256x256/apps/asha-manager.png" "$STAGE/asha-manager.png"
mkdir -p "$DIST"
OUT="$DIST/ASHA_Manager_${VERSION}_metadata.tar.gz"
tar --sort=name --owner=0 --group=0 --numeric-owner -C "$STAGE" -czf "$OUT" .
echo "built: $OUT ($(stat -c%s "$OUT") bytes)"
