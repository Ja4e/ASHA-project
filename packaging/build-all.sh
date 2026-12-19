#!/usr/bin/env bash
# The one entry point: builds the release binaries, then every
# packaging artifact the local toolchain can produce. deb (dpkg-deb or
# ar/tar) + AppDir are always producible here; AppImage/rpm/Flatpak/snap
# need their respective toolchains and print a SKIP with the exact
# command to run elsewhere. Output defaults to dist/ (ignored by git;
# set DIST_DIR to build elsewhere).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
export DIST_DIR="${DIST_DIR:-$ROOT/dist}"
export LOCALE_DIR="${LOCALE_DIR:-$DIST_DIR/locale}"
cd "$ROOT/asha-rust"
cargo build --release --bins
cd "$ROOT"
# The translations: po/<lang>.po → dist/locale (skipped when no
# languages are listed; the app then runs in English).
python3 -B tools/compile_po.py --out "$LOCALE_DIR"
bash packaging/build-deb.sh
bash packaging/build-appdir.sh
bash packaging/build-meta.sh
if command -v rpmbuild >/dev/null 2>&1; then
  bash packaging/build-rpm.sh
else
  echo "SKIP rpm: install rpm (rpmbuild), then: bash packaging/build-rpm.sh"
fi
if command -v linuxdeploy >/dev/null 2>&1 || [ -n "${LINUXDEPLOY:-}" ]; then
  bash packaging/appimage/build-appimage.sh
else
  echo "SKIP AppImage: install linuxdeploy, then: bash packaging/appimage/build-appimage.sh"
fi
if command -v flatpak-builder >/dev/null 2>&1; then
  bash packaging/flatpak/build-flatpak.sh
else
  echo "SKIP Flatpak: install flatpak-builder + org.gnome.Sdk//47, then: bash packaging/flatpak/build-flatpak.sh"
fi
if command -v mksquashfs >/dev/null 2>&1; then
  bash packaging/snap/build-snap.sh
else
  echo "SKIP snap: install squashfs-tools (mksquashfs), then: bash packaging/snap/build-snap.sh"
fi
