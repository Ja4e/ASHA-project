#!/usr/bin/env bash
# Build a squashfs Snap from the already-built release binaries and
# metadata: <dist>/asha-manager_<ver>_amd64.snap
# Uses mksquashfs directly (squashfs-tools) so the release runner does
# not need snapd/LXD; the staged tree carries meta/snap.yaml, the
# binaries, icons, desktop/AppStream metadata and compiled catalogs.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
RUST="$ROOT/asha-rust"
TG="${CARGO_TARGET_DIR:-$RUST/target}/release"
DIST="${DIST_DIR:-$ROOT/dist}"
LOCALE="${LOCALE_DIR:-$ROOT/dist/locale}"
VERSION="$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$RUST/Cargo.toml" | head -n1)"
[ -n "$VERSION" ] || { echo "could not read workspace version" >&2; exit 1; }
command -v mksquashfs >/dev/null 2>&1 || { echo "mksquashfs not found; install squashfs-tools" >&2; exit 1; }
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
mkdir -p "$STAGE/meta/gui" "$STAGE/bin" "$STAGE/share/icons" \
         "$STAGE/share/applications" "$STAGE/share/metainfo" "$STAGE/share/locale"
install -m 0755 "$TG/asha-manager" "$STAGE/bin/asha-manager"
install -m 0755 "$TG/asha-sink-app" "$STAGE/bin/asha-sink-app"
cp -r "$ROOT/assets/icons/hicolor" "$STAGE/share/icons/hicolor"
install -m 0644 "$ROOT/packaging/meta/asha-manager.desktop" "$STAGE/share/applications/asha-manager.desktop"
cp "$ROOT/packaging/meta/asha-manager.desktop" "$STAGE/meta/gui/asha-manager.desktop"
cp "$ROOT/assets/icons/hicolor/512x512/apps/asha-manager.png" "$STAGE/meta/gui/icon.png"
install -m 0644 "$ROOT/packaging/meta/appdata.xml" \
  "$STAGE/share/metainfo/io.github.ja4e.asha-manager.appdata.xml"
if [ -d "$LOCALE" ]; then
  cp -r "$LOCALE/." "$STAGE/share/locale/"
fi
cat > "$STAGE/meta/snap.yaml" <<YAML
name: asha-manager
title: ASHA Manager
version: "${VERSION}"
summary: Manage ASHA Bluetooth hearing aids
description: |
  Pair, connect and stream audio to hearing aids implementing the ASHA
  GATT profile over Bluetooth LE. GTK4 interface, PipeWire sink,
  event-driven telemetry.
license: AGPL-3.0-or-later
base: core24
grade: stable
confinement: strict
architectures:
  - amd64
icon: meta/gui/icon.png
apps:
  asha-manager:
    command: bin/asha-manager
    desktop: share/applications/asha-manager.desktop
    plugs:
      - desktop
      - desktop-legacy
      - wayland
      - x11
      - network
      - bluez
      - audio-playback
      - hardware-observe
YAML
mkdir -p "$DIST"
OUT="$DIST/asha-manager_${VERSION}_amd64.snap"
mksquashfs "$STAGE" "$OUT" -noappend -comp xz -all-root -quiet
echo "built: $OUT ($(stat -c%s "$OUT") bytes)"
