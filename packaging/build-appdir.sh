#!/usr/bin/env bash
# Assemble <dist>/AppDir — the AppImage payload (consumed by
# appimage/build-appimage.sh) and ALSO usable as a portable,
# run-in-place tree: <dist>/AppDir/AppRun starts the manager.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
RUST="$ROOT/asha-rust"
TG="${CARGO_TARGET_DIR:-$RUST/target}/release"
DIST="${DIST_DIR:-$ROOT/dist}"
LOCALE="${LOCALE_DIR:-$ROOT/dist/locale}"
APP="$DIST/AppDir"
rm -rf "$APP"
mkdir -p "$DIST" "$APP/usr/bin" "$APP/usr/share/applications" "$APP/usr/share/icons/hicolor" \
         "$APP/usr/share/metainfo"

install -m 0755 "$TG/asha-manager"  "$APP/usr/bin/asha-manager"
install -m 0755 "$TG/asha-sink-app" "$APP/usr/bin/asha-sink-app"
install -m 0644 "$ROOT/packaging/appimage/asha-manager.desktop" \
                "$APP/usr/share/applications/asha-manager.desktop"
install -m 0644 "$ROOT/packaging/meta/appdata.xml" \
                "$APP/usr/share/metainfo/io.github.ja4e.asha-manager.appdata.xml"
cp -r "$ROOT/assets/icons/hicolor/." "$APP/usr/share/icons/hicolor/"
# The compiled translations: the AppRun's bundled search path and the
# system theme both resolve from here.
if [ -d "$LOCALE" ]; then
  mkdir -p "$APP/usr/share/locale"
  cp -r "$LOCALE/." "$APP/usr/share/locale/"
fi

# AppDir convention: AppRun + the top-level icon/desktop pair.
cat > "$APP/AppRun" <<'RUN'
#!/usr/bin/env bash
HERE="$(dirname "$(readlink -f "$0")")"
export PATH="$HERE/usr/bin:$PATH"
# The sink binary is co-installed; the manager finds it next to itself.
export ASHA_ASHA_SINK_SOURCE_TARGET_DIR="$HERE/usr/bin"
# The bundled translations (asha-i18n falls back to the system
# /usr/share/locale when absent).
export ASHA_LOCALE_DIR="$HERE/usr/share/locale"
exec "$HERE/usr/bin/asha-manager" "$@"
RUN
chmod 0755 "$APP/AppRun"
install -m 0644 "$ROOT/assets/icons/hicolor/256x256/apps/asha-manager.png" "$APP/asha-manager.png"
install -m 0644 "$ROOT/packaging/appimage/asha-manager.desktop" "$APP/asha-manager.desktop"
echo "AppDir assembled: $APP"
