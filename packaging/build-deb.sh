#!/usr/bin/env bash
# Produce dist/asha-manager_<ver>_amd64.deb from the release binaries
# with dpkg-deb alone (no pbuilder/mkdebian needed). Run after
# `cargo build --release --bins` in asha-rust/.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
RUST="$ROOT/asha-rust"
TG="${CARGO_TARGET_DIR:-$RUST/target}/release"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

mkdir -p "$STAGE/DEBIAN" "$STAGE/usr/bin" "$STAGE/usr/share/applications" \
         "$STAGE/usr/share/metainfo" "$STAGE/usr/share/icons/hicolor"

install -m 0755 "$TG/asha-manager"     "$STAGE/usr/bin/asha-manager"
install -m 0755 "$TG/asha-sink-app"    "$STAGE/usr/bin/asha-sink-app"
install -m 0644 "$ROOT/packaging/meta/asha-manager.desktop" \
                "$STAGE/usr/share/applications/asha-manager.desktop"
install -m 0644 "$ROOT/packaging/meta/appdata.xml" \
                "$STAGE/usr/share/metainfo/io.github.ja4e.asha-manager.appdata.xml"
cp -r "$ROOT/assets/icons/hicolor/." "$STAGE/usr/share/icons/hicolor/"
# The compiled translations (tools/compile_po.py output; a no-op
# when dist/locale is absent — an untranslated build stays valid).
if [ -d "$ROOT/dist/locale" ]; then
  mkdir -p "$STAGE/usr/share/locale"
  cp -r "$ROOT/dist/locale/." "$STAGE/usr/share/locale/"
fi
cp "$ROOT/packaging/deb/DEBIAN/control" "$STAGE/DEBIAN/control"
cp "$ROOT/packaging/deb/DEBIAN/postinst" "$STAGE/DEBIAN/postinst"
cp "$ROOT/packaging/deb/DEBIAN/postrm" "$STAGE/DEBIAN/postrm"
chmod 0755 "$STAGE/DEBIAN/postinst" "$STAGE/DEBIAN/postrm"

mkdir -p "$ROOT/dist"
OUT="$ROOT/dist/asha-manager_0.0.1_amd64.deb"
dpkg-deb --build --root-owner-group "$STAGE" "$OUT"
echo "built: $OUT ($(stat -c%s "$OUT") bytes)"
