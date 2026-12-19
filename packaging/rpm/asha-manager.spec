Name:           asha-manager
Version:        0.0.1
Release:        1%{?dist}
Summary:        Manage ASHA Bluetooth hearing aids
License:        AGPL-3.0-or-later
URL:            https://example.invalid/asha-manager
Source0:        asha-manager-0.0.1.tar.gz

BuildRequires:  rust-toolset, cargo, pkgconfig(gtk4), pkgconfig(alsa)
Requires:       bluez, gtk4, pipewire

%description
Pair, connect and stream audio to hearing aids implementing the ASHA
GATT profile over Bluetooth LE. GTK4 interface, PipeWire sink,
event-driven telemetry.

%prep
%setup -q -n asha-manager-0.0.1

%build
cd asha-rust
cargo build --release --bins

%install
cd asha-rust
install -D -m 0755 target/release/asha-manager %{buildroot}%{_bindir}/asha-manager
install -D -m 0755 target/release/asha-sink-app %{buildroot}%{_bindir}/asha-sink-app
for f in %{buildroot}%{_bindir}/*; do strip --strip-unneeded "$f" 2>/dev/null || :; done
for size in 16 22 24 32 36 42 48 64 72 96 128 192 256 384 512; do
  install -D -m 0644 ../assets/icons/hicolor/${size}x${size}/apps/asha-manager.png \
    %{buildroot}%{_datadir}/icons/hicolor/${size}x${size}/apps/asha-manager.png
done
install -D -m 0644 ../assets/icons/hicolor/scalable/apps/asha-manager.svg \
  %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/asha-manager.svg
install -D -m 0644 ../packaging/meta/asha-manager.desktop %{buildroot}%{_datadir}/applications/asha-manager.desktop
install -D -m 0644 ../packaging/meta/appdata.xml %{buildroot}%{_metainfodir}/io.github.ja4e.asha-manager.appdata.xml
%{_datadir}/locale/*/LC_MESSAGES/asha-manager.mo
# The compiled translations (dist/locale from tools/compile_po.py).
mkdir -p %{buildroot}%{_datadir}/locale
cp -r ../dist/locale/. %{buildroot}%{_datadir}/locale/ 2>/dev/null || :

%files
%{_bindir}/asha-manager
%{_bindir}/asha-sink-app
%{_datadir}/icons/hicolor/*/apps/asha-manager.*
%{_datadir}/icons/hicolor/scalable/apps/asha-manager.svg
%{_datadir}/applications/asha-manager.desktop
%{_metainfodir}/io.github.ja4e.asha-manager.appdata.xml
