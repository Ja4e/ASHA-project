# Installation

System requirements, distribution packages, and install/uninstall
steps. Build-from-source details are in [BUILDING.md](BUILDING.md);
there is no published binary release yet.

## Supported distributions

The application is a Linux-native GTK4 + BlueZ D-Bus + PipeWire
program. It was developed and tested on a rolling Debian/trixie-based
userland inside its verification sandbox; any current distribution
providing the packages below should work, but **only the build/test
environment used during development is actually verified** — see
[COMPATIBILITY.md](COMPATIBILITY.md).

## Runtime requirements

| Requirement | Used by | Notes |
| --- | --- | --- |
| BlueZ (`bluetoothd`) | device discovery, connection, GATT | accessed over the native D-Bus API; `bluetoothctl` is **not** required |
| PipeWire **or** PulseAudio | audio output, the optional combiner | the bundled Rust sink links against PipeWire at build time; `pactl` is needed for the combiner |
| GTK4 libraries | the GUI | the manager itself runs headless with `--no-gtk-ui` |
| D-Bus (system bus) | BlueZ communication | standard on every desktop distribution |
| `systemctl`, `rfkill` | only for `APP.ENABLE_BLUETOOTH` startup helper | `sudo` only after a permission error |
| `pactl` | only for the audio combiner | from `pipewire-utils` / `pulseaudio-utils` |

## Build requirements

| Requirement | Why |
| --- | --- |
| Rust (stable) + cargo | the workspace (via [rustup](https://rustup.rs) recommended) |
| `pkg-config` | native library discovery |
| `libclang` (clang development files) | bindgen, for the PipeWire bindings |
| GTK4 development packages | `asha-gui` crate |
| PipeWire development headers (`libpipewire-0.3`, `spa-0.2`) | the sink (`asha-sink`/`asha-sink-app`) |
| `cmake`, glib2/gio development files | **only** for the optional C++ fallback sink under `native/` |

## Fedora

```bash
sudo dnf install rust cargo pkgconf-pkg-config clang clang-libs \
                 gtk4-devel pipewire-devel \
                 cmake glib2-devel
# runtime:
sudo dnf install bluez pipewire pipewire-utils
```

## Arch Linux

```bash
sudo pacman -S rust pkgconf clang gtk4 pipewire cmake glib2
# runtime:
sudo pacman -S bluez pipewire pipewire-utils   # pipewire-utils provides pactl
```

> Package names verified against the build dependencies used by this
> project (pkg-config modules `gtk4`, `libpipewire-0.3`, `spa-0.2`,
> `glib-2.0`, `gio-2.0`); they are the standard names on both
> distributions. **Not verified by installing on those distributions
> inside this project's test environment** — if a name differs on your
> release, please open an issue.

## Installing from source

```bash
git clone <repository> asha_manager
cd asha_manager/asha-rust
cargo build --release
```

To make the binaries available system-wide (choose the prefix you
want):

```bash
sudo install -Dm755 target/release/asha-manager  /usr/local/bin/asha-manager
sudo install -Dm755 target/release/asha-sink-app /usr/local/bin/asha-sink-app
```

The manager finds the sink either next to itself, on `PATH`, or via
the `ASHA.TARGET_DIR` setting (see the sink discovery rules in
[BUILDING.md](BUILDING.md#binary-locations-and-sink-discovery)).

## Verification steps

1. `asha-manager --help` prints the concise common-option help;
   `asha-manager --help-advanced` prints the complete flag surface
   (the binary also supports `--version`, reporting the workspace
   version in `asha-rust/Cargo.toml`).
2. First launch with no config (`HOME` pointing at an isolated
   directory) creates `~/.config/asha_manager/config.json` and prints
   `[FIRST-RUN]` diagnostics naming the checked path, generated
   default, next action, and `asha-manager --gtk-ui`; it no longer
   exits 3 for recoverable first-run configuration.
3. `asha-manager --gtk-ui --use-dbus` opens the setup view when no
   hearing aids are configured (discovery, candidate roles, explicit
   confirmation, safe pairing, canonical config save) and transitions
   to normal management afterwards. `asha-manager --use-dbus --no-gtk-ui
   --primary-device LeftAid` also starts from CLI-only configuration.
4. The test suite: `cd asha-rust && cargo test --workspace`
   ([TESTING.md](TESTING.md)).

## Permissions and service requirements

- The application talks to BlueZ on the **system bus**; a normal
  desktop session user can do this. Pairing may require the BlueZ
  agent registration (`DBUS.AGENT`).
- The run lock lives in `/run/user/<uid>/asha_manager` by default; on
  systems without a user session (`$XDG_RUNTIME_DIR` unset) pass
  `--lock-dir` to a writable directory.
- Nothing needs root. `sudo` is only invoked — after a permission
  error — by the optional `APP.ENABLE_BLUETOOTH` startup helper.

## Uninstallation

Remove the installed binaries and, if desired, your configuration:

```bash
sudo rm -f /usr/local/bin/asha-manager /usr/local/bin/asha-sink-app
rm -rf ~/.config/asha_manager
```

The application leaves no other state behind (the run lock directory
is removed on clean shutdown).
