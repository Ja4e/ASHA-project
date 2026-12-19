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
if command -v linuxdeploy >/dev/null 2>&1 || [ -n "${LINUXDEPLOY:-}" ]; then
  bash packaging/appimage/build-appimage.sh
else
  echo "SKIP AppImage: install linuxdeploy, then: bash packaging/appimage/build-appimage.sh"
fi
if command -v rpmbuild >/dev/null 2>&1; then
  echo "(rpmbuild present — run: rpmbuild -bb packaging/rpm/asha-manager.spec)"
else
  echo "SKIP rpm: install rpmbuild, then: rpmbuild -bb packaging/rpm/asha-manager.spec"
fi
if command -v flatpak-builder >/dev/null 2>&1; then
  echo "(flatpak-builder present — run: flatpak-builder --install --user dist/flatpak-build packaging/flatpak/io.github.ja4e.asha-manager.json)"
else
  echo "SKIP Flatpak: install flatpak-builder, then: flatpak-builder --force-clean dist/flatpak-build packaging/flatpak/io.github.ja4e.asha-manager.json"
fi
if command -v snapcraft >/dev/null 2>&1; then
  echo "(snapcraft present — run: snapcraft --use-lxd in the repo root)"
else
  echo "SKIP snap: install snapcraft, then run 'snapcraft --use-lxd' (snapcraft.yaml lives at packaging/snap/)"
fi
