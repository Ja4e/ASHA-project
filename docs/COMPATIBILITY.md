# Compatibility

What environments and device classes this project supports, and the
honest state of that support.

## Operating system

- **Linux only.** The application depends on BlueZ's D-Bus API, GTK4,
  and PipeWire (build time; PipeWire or PulseAudio at runtime).
- Developed and tested against a Debian/trixie-class userland in the
  verification environment. Fedora and Arch package names are provided
  in [INSTALLATION.md](INSTALLATION.md) from the build dependency
  list, but **installation on those distributions has not been
  performed by this project** — treat them as expected-correct, not
  verified.

## Desktop stacks

| Stack | Expectation |
| --- | --- |
| PipeWire (modern default) | supported; the sink is a native PipeWire client, the combiner uses `pactl` |
| PulseAudio (classic) | expected to work through pipewire-pulse/pulseaudio's `pactl`; **not verified** |
| No audio server | the manager runs; audio features wait for their per-command timeouts and log the outcome (the application stays responsive) |
| Wayland / X11 | GTK4 on either; the GUI tests run under Xvfb (X11). **Wayland not exercised** |
| Headless | supported with `--no-gtk-ui` |

## BlueZ

- Any BlueZ providing the standard `org.bluez` D-Bus API with GATT.
  The advertisement-monitor (`or_patterns`) registration is attempted;
  its absence is tolerated.
- The legacy `bluetoothctl` subprocess backend is retired; its
  settings (`BTP.*`) remain registered for compatibility.

## ASHA device classes

- Devices implementing the ASHA GATT service
  (`0000fdf0-…`) with the read-only-properties + audio-control-point
  + volume characteristics, advertising a name you configure.
- **No specific vendor or model is claimed supported** — there is no
  over-the-air evidence for any device (see
  [HARDWARE_SUPPORT.md](HARDWARE_SUPPORT.md)).

## Historical: the Python implementation

This project was migrated from a Python implementation to Rust; the
Rust workspace is the application since the migration completed. The
Python code was removed; its behaviour is preserved as the recorded
oracle for the differential tests. The archived engineering records
of that migration were consolidated; see the git history.

## Known incompatibilities / non-goals

- Not a hearing-aid fitting or configuration tool: audio streaming,
  volume and latency only.
- No Windows/macOS/Android support.
- No Bluetooth Classic audio (A2DP/HFP) — ASHA only.
