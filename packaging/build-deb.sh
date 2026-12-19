#!/usr/bin/env bash
# Produce <dist>/asha-manager_<ver>_amd64.deb from the release binaries.
# Uses dpkg-deb when available, otherwise builds the same ar-based
# Debian package format with ar/tar (no root or dpkg toolchain needed).
# Run after `cargo build --release --bins` in asha-rust/.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
RUST="$ROOT/asha-rust"
TG="${CARGO_TARGET_DIR:-$RUST/target}/release"
DIST="${DIST_DIR:-$ROOT/dist}"
LOCALE="${LOCALE_DIR:-$ROOT/dist/locale}"
VERSION="$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$RUST/Cargo.toml" | head -n1)"
[ -n "$VERSION" ] || { echo "could not read workspace version from $RUST/Cargo.toml" >&2; exit 1; }
STAGE="$(mktemp -d)"
WORK="$(mktemp -d)"
trap 'rm -rf "$STAGE" "$WORK"' EXIT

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
# when the locale tree is absent — an untranslated build stays valid).
if [ -d "$LOCALE" ]; then
  mkdir -p "$STAGE/usr/share/locale"
  cp -r "$LOCALE/." "$STAGE/usr/share/locale/"
fi
cp "$ROOT/packaging/deb/DEBIAN/control" "$STAGE/DEBIAN/control"
sed -i "s/^Version: .*/Version: $VERSION/" "$STAGE/DEBIAN/control"
cp "$ROOT/packaging/deb/DEBIAN/postinst" "$STAGE/DEBIAN/postinst"
cp "$ROOT/packaging/deb/DEBIAN/postrm" "$STAGE/DEBIAN/postrm"
chmod 0755 "$STAGE/DEBIAN/postinst" "$STAGE/DEBIAN/postrm"

mkdir -p "$DIST"
OUT="$DIST/asha-manager_${VERSION}_amd64.deb"
if command -v dpkg-deb >/dev/null 2>&1; then
  dpkg-deb --build --root-owner-group "$STAGE" "$OUT"
else
  command -v ar >/dev/null 2>&1 || { echo "need dpkg-deb or ar to build the deb" >&2; exit 1; }
  # Minimal conventional Debian package: ar(debian-binary,
  # control.tar.xz, data.tar.xz). This keeps package builds working
  # on minimal hosts without dpkg-deb (the release runner uses it).
  ( cd "$STAGE" && find usr -type f -print0 | sort -z | xargs -0 md5sum > DEBIAN/md5sums )
  ( cd "$STAGE/DEBIAN" && tar --sort=name --owner=0 --group=0 --numeric-owner \
      -cJf "$WORK/control.tar.xz" ./control ./postinst ./postrm ./md5sums )
  ( cd "$STAGE" && tar --sort=name --owner=0 --group=0 --numeric-owner \
      --exclude=./DEBIAN -cJf "$WORK/data.tar.xz" . )
  printf '2.0\n' > "$WORK/debian-binary"
  ( cd "$WORK" && rm -f "$OUT" && ar rcsD "$OUT" debian-binary control.tar.xz data.tar.xz )
fi
echo "built: $OUT ($(stat -c%s "$OUT") bytes)"
