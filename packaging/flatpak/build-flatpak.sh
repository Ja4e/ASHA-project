#!/usr/bin/env bash
# Build a single-file Flatpak bundle from the already-built release
# binaries: <dist>/ASHA_Manager_<ver>_x86_64.flatpak
# Needs flatpak + flatpak-builder and the org.gnome.Sdk//47 runtime
# (the GitHub release workflow installs them; local builds can skip).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
RUST="$ROOT/asha-rust"
TG="${CARGO_TARGET_DIR:-$RUST/target}/release"
DIST="${DIST_DIR:-$ROOT/dist}"
LOCALE="${LOCALE_DIR:-$ROOT/dist/locale}"
VERSION="$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$RUST/Cargo.toml" | head -n1)"
[ -n "$VERSION" ] || { echo "could not read workspace version" >&2; exit 1; }
command -v flatpak >/dev/null 2>&1 || { echo "flatpak not found" >&2; exit 1; }
command -v flatpak-builder >/dev/null 2>&1 || { echo "flatpak-builder not found" >&2; exit 1; }
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
PAYLOAD="$WORK/payload"
mkdir -p "$PAYLOAD/bin" "$PAYLOAD/icons" "$PAYLOAD/share/applications" \
         "$PAYLOAD/share/metainfo" "$PAYLOAD/share/locale"
install -m 0755 "$TG/asha-manager" "$PAYLOAD/bin/asha-manager"
install -m 0755 "$TG/asha-sink-app" "$PAYLOAD/bin/asha-sink-app"
cp -r "$ROOT/assets/icons/hicolor" "$PAYLOAD/icons/hicolor"
# Flatpak's desktop/icon export validation expects the desktop Icon=
# value to match the app id. Keep the asha-manager icon name too (the
# GTK window sets it by name), and add the app-id alias for the launcher.
find "$PAYLOAD/icons/hicolor" -type f -name 'asha-manager.*' | while IFS= read -r icon; do
  ext="${icon##*.}"
  cp "$icon" "$(dirname "$icon")/io.github.ja4e.asha-manager.${ext}"
done
sed 's/^Icon=.*/Icon=io.github.ja4e.asha-manager/' \
  "$ROOT/packaging/meta/asha-manager.desktop" \
  > "$PAYLOAD/share/applications/io.github.ja4e.asha-manager.desktop"
install -m 0644 "$ROOT/packaging/meta/appdata.xml" \
  "$PAYLOAD/share/metainfo/io.github.ja4e.asha-manager.appdata.xml"
if [ -d "$LOCALE" ]; then
  cp -r "$LOCALE/." "$PAYLOAD/share/locale/"
fi
cat > "$WORK/manifest.json" <<JSON
{
  "app-id": "io.github.ja4e.asha-manager",
  "runtime": "org.gnome.Platform",
  "runtime-version": "47",
  "sdk": "org.gnome.Sdk",
  "command": "asha-manager",
  "finish-args": [
    "--share=network",
    "--socket=wayland",
    "--socket=fallback-x11",
    "--socket=pulseaudio",
    "--system-talk-name=org.bluez",
    "--device=dri"
  ],
  "modules": [
    {
      "name": "asha-manager",
      "buildsystem": "simple",
      "build-commands": [
        "install -Dm755 bin/asha-manager /app/bin/asha-manager",
        "install -Dm755 bin/asha-sink-app /app/bin/asha-sink-app",
        "mkdir -p /app/share/icons && cp -r icons/hicolor /app/share/icons/hicolor",
        "install -Dm644 share/applications/io.github.ja4e.asha-manager.desktop /app/share/applications/io.github.ja4e.asha-manager.desktop",
        "install -Dm644 share/metainfo/io.github.ja4e.asha-manager.appdata.xml /app/share/metainfo/io.github.ja4e.asha-manager.appdata.xml",
        "if [ -d share/locale ]; then mkdir -p /app/share/locale && cp -r share/locale/. /app/share/locale/; fi"
      ],
      "sources": [
        { "type": "dir", "path": "payload" }
      ]
    }
  ]
}
JSON
REPO="$WORK/repo"
# Run from the temporary work directory: flatpak-builder otherwise
# creates .flatpak-builder/ in the caller's checkout.
( cd "$WORK" && flatpak-builder --force-clean --disable-rofiles-fuse \
    --repo="$REPO" --default-branch=stable \
    "$WORK/build" "$WORK/manifest.json" )
mkdir -p "$DIST"
OUT="$DIST/ASHA_Manager_${VERSION}_x86_64.flatpak"
flatpak build-bundle --arch=x86_64 "$REPO" "$OUT" io.github.ja4e.asha-manager stable
echo "built: $OUT ($(stat -c%s "$OUT") bytes)"
