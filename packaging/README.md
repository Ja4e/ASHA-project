# ASHA Manager 0.0.1 — packaging

One source tree, five package formats. All of them ship the same two
binaries (`asha-manager`, `asha-sink-app`) + the complete
`assets/icons/hicolor` theme + the desktop launcher, so the window icon
and Alt-Tab logo look identical everywhere. The same theme is copied
beside `target/release/asha-manager` by the build script, so a plain
`cargo build --release` development run also shows the icon.

| Format | Build command (needs) | Output (all include the hicolor icon theme) |
| --- | --- | --- |
| deb | `packaging/build-deb.sh` (dpkg-deb or ar/tar) | `dist/asha-manager_0.0.1_amd64.deb` |
| rpm | `packaging/build-rpm.sh` (rpmbuild) | `dist/asha-manager_0.0.1-1.x86_64.rpm` |
| AppDir | `packaging/build-appdir.sh` | `dist/AppDir/` and `dist/ASHA_Manager-0.0.1-x86_64.AppDir.tar.gz` |
| AppImage | `packaging/build-appdir.sh` + `packaging/appimage/build-appimage.sh` (linuxdeploy) | `dist/ASHA_Manager-0.0.1-x86_64.AppImage` |
| Flatpak | `packaging/flatpak/build-flatpak.sh` (flatpak-builder + org.gnome.Sdk//47) | `dist/ASHA_Manager_0.0.1_x86_64.flatpak` |
| snap | `packaging/snap/build-snap.sh` (mksquashfs) | `dist/asha-manager_0.0.1_amd64.snap` |
| metadata | `packaging/build-meta.sh` | `dist/ASHA_Manager_0.0.1_metadata.tar.gz` (desktop, AppStream, icons) |

`packaging/build-all.sh` runs everything the local machine can:
release binaries → deb → AppDir, and prints the exact command for the
formats whose toolchains are absent.

`dist/` is **local build output, ignored by git and excluded from the
source archive**: it holds the compiled binaries in `AppDir/`, the
compiled `.mo` catalogs in `locale/`, and the built `.deb` / AppImage.
It is never committed. For a release, `python3 -B tools/release.py`
builds these artifacts into a temporary directory and attaches them to
the GitHub release; the `release packages` GitHub Actions workflow
rebuilds and attaches them automatically on every published release or
version tag push (and can be run manually with a tag). The build
scripts honour `DIST_DIR` / `LOCALE_DIR` to write somewhere other than
`dist/`.

## What lands where (deb/rpm shown; the others mirror it)

* `/usr/bin/asha-manager`, `/usr/bin/asha-sink-app` — the release binaries
* `/usr/share/icons/hicolor/{16..512}/apps/asha-manager.png` + `scalable/…svg`
  — the icon; `gtk-update-icon-cache` runs in postinst
* `/usr/share/applications/asha-manager.desktop` — the launcher (runs
  `asha-manager`, `StartupWMClass=asha-manager` groups the Alt-Tab)
* `/usr/share/metainfo/…appdata.xml` — the release notes source

## Translations in packages

Every format also installs the compiled gettext catalogs from
`dist/locale/` (built by `tools/compile_po.py` from `po/<lang>.po`;
`build-all.sh` runs it automatically): `<prefix>/share/locale/<lang>/
LC_MESSAGES/asha-manager.mo`. The AppImage additionally exports
`ASHA_LOCALE_DIR` from its `AppRun`. A language with no catalog
falls back to English inside the same package — no per-language
packages.

The AppImage `AppRun` sets `ASHA_ASHA_SINK_SOURCE_TARGET_DIR` (the
canonical `ASHA.SINK.SOURCE.TARGET_DIR` ENV spelling) to its own
`usr/bin` so the manager finds the sink binary inside the image; the
Flatpak manifest and the snap both carry the same two binaries and
grant `org.bluez` talk / the `bluez` plug respectively.
