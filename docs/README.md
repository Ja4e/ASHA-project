# asha_manager

Connection and audio manager for **ASHA (Audio Streaming for Hearing
Aids)** devices on Linux.

asha_manager finds your configured hearing devices through BlueZ,
connects them over the native D-Bus API (no `bluetoothctl` involved),
starts the bundled ASHA PipeWire sink, and keeps the devices connected.
It is written in Rust; the manager, the GTK4 window and the audio sink
are all native binaries from this repository's workspace.

Optional features:

- an audio combiner that uses `pactl` null sinks and loopbacks, with
  per-output latency;
- GATT volume writes;
- secondary-device reconnect with backoff;
- packet-loss latency adjustment;
- manual pairing;
- a small GTK4 window for latency and manual GATT volume;
- device-removal policies (`REMOVAL.*`), connection pacing
  (`DELAY.*`), and a connect-failure cooldown.

> **Verification status (read this before buying hardware).**
>
> | Tier | Status |
> | --- | --- |
> | Implemented and unit/integration-tested (mocked BlueZ D-Bus, mock bus, Xvfb GUI) | Yes — `cargo test --workspace` |
> | Tested against live D-Bus / PipeWire services | Partially — live PipeWire sink tests, the native dual-output end-to-end suite (`asha-audio/tests/pw_live_routes.rs`, a private PipeWire + WirePlumber graph: server-acknowledged topology, real audio through both branches, strict HOLD/RELEASE, verified volume readback), and GUI tests under Xvfb |
> | Verified with real hearing aids over the air | **Partially — one ASHA hearing aid on one Linux/BlueZ/PipeWire host (2026-12-18): adapter power cycles, BlueZ restart, reconnect retries, shutdown while OFF/Connect-pending, and sink `STREAMING` with aid `AudioStatus OK`. No second aid/combiner, no subjective audibility test, and no long-duration hardware soak.** |
>
> All automated tests mock Bluetooth and audio. The automated suite is
> **not** an over-the-air claim; the recorded single-aid hardware
> validation is separate and has the limits above. See
> [HARDWARE_SUPPORT](HARDWARE_SUPPORT.md) for what is known
> and what is not.

## Contents

- [Requirements](#requirements)
- [Installation and building](#installation-and-building)
- [Quick start](#quick-start)
- [Configuration](#configuration)
- [GUI](#gui)
- [CLI](#cli)
- [Testing](#testing)
- [Troubleshooting](#troubleshooting)
- [Known limitations](#known-limitations)
- [Contributing](#contributing)
- [License](#license)
- [Documentation index](#documentation-index)

## Requirements

**System**

- Linux with BlueZ (the `bluetoothd` daemon; the native D-Bus API is
  used, `bluetoothctl` is not required).
- A PipeWire or PulseAudio server that provides `pactl` (only needed
  for the optional audio combiner), and PipeWire headers at build time
  for the sink.
- GTK4 libraries for the GUI (the application itself runs headless
  with `--no-gtk-ui`).
- For `APP.ENABLE_BLUETOOTH` (`--enable-bluetooth`): `systemctl`,
  `rfkill` and, only after a permission error, `sudo`.

**Toolchain (building from source)**

- Rust (stable) via rustup, `cargo`, `pkg-config`, `libclang`
  (bindgen), GTK4 development packages, PipeWire development packages
  (`libpipewire-0.3`, `spa-0.2`), and — for the optional C++ sink
  fallback — `cmake`, `glib2`/`gio` development packages.

Exact package names per distribution:
[docs/INSTALLATION.md](INSTALLATION.md). Build details and the
reproducible-build procedure: [docs/BUILDING.md](BUILDING.md).

## Installation and building

There is no published binary release yet. Build from source:

```bash
git clone <this repository>
cd asha-rust
cargo build --release
# binaries: target/release/asha-manager, target/release/asha-sink-app, target/release/mock_bluez
```

First run:

```bash
./target/release/asha-manager --config config.json --use-dbus
```

See [docs/BUILDING.md](BUILDING.md) for the environment variables
needed on minimal systems, the C++ fallback sink build, and the
verification steps.

## Repository layout

The Rust workspace lives under `asha-rust/` rather than the repository
root: the root also carries the vendored C++ fallback sink
(`native/`), the documentation tree (`docs/`, including the
configuration reference under `docs/config/`), the validation tooling
(`tools/`) and the generated sample configuration. Build from
`asha-rust/` (all commands in [docs/BUILDING.md](BUILDING.md)
assume that working directory; CI uses the same path).

[`config.example.json`](config.example.json) lives at the root — the
full generated reference (every setting at its default). The shorter
canonical starting point is
[`config.minimal.example.json`](../config.minimal.example.json).
Regenerate the full reference with
`python -B tools/example_config.py --write`. Your own configuration
is not tracked.

## Quick start

1. **First run needs no configuration file.** A missing
   `~/.config/asha_manager/config.json` is created atomically as a
   minimal valid config (private `0700` parent directories, `0600`
   file; existing/malformed files are never replaced). Canonical
   device keys are nested under `APP.SESSION.DEVICES.PRIMARY_DEVICES`
   and `APP.SESSION.DEVICES.SECONDARY_DEVICES`; legacy
   `APP.PRIMARY_DEVICES` / `APP.SECONDARY_DEVICES` spellings remain
   accepted aliases.

   Guided setup:

   ```bash
   asha-manager --gtk-ui --use-dbus
   ```

   The setup view explains discovery, lists only compatible ASHA
   hearing aids, lets you assign Left/Right/Monaural roles, asks for
   explicit confirmation before pairing through the shared bounded
   manual-pairing workflow and saving identities, then transitions to
   normal management in the same window/backend.

   CLI-only configuration (no JSON editing):

   ```bash
   asha-manager --use-dbus --no-gtk-ui \
     --primary-device "LeftAid" --secondary-device "RightAid"
   ```

   Startup diagnostics name the checked path, whether a default was
   generated, the next action, and `asha-manager --gtk-ui`. A missing
   explicit `--config PATH` remains a config error; `./config.json`
   is not auto-discovered.

2. **Editing the file instead:** start from
   [`config.minimal.example.json`](../config.minimal.example.json) for
   the ordinary canonical keys, or
   [`config.example.json`](config.example.json) for the complete
   reference. Device lists accept name fragments or exact MAC addresses.

3. **If it exits immediately with `Config error: …`,** the startup
   check rejected a value. It lists every problem at once and runs
   before any Bluetooth or audio change. Fix the named setting and run
   again.

## Configuration

**Precedence:** environment variable **>** command-line flag **>**
JSON file **>** built-in default.

**Names:** each setting `SECTION.KEY` has these forms:

| Where | Form | Example for `GATT.VOLUME_VALUE` |
| --- | --- | --- |
| JSON | nested object | `{"GATT": {"VOLUME_VALUE": "0xE0"}}` |
| CLI | `--section-key` | `--gatt-volume-value 0xE0` |
| ENV | `ASHA_SECTION_KEY` | `ASHA_GATT_VOLUME_VALUE=0xE0` |

Lists are given as JSON on the CLI and in ENV, for example
`--app-primary-devices '["My Aid"]'`. Some lists also have a repeatable
shortcut, such as `--primary-device "My Aid"`. Booleans are
`true`/`false` in JSON and ENV, and `--flag` / `--no-flag` on the CLI.

**Restart required:** nearly all settings are read once at startup.
Edits to the file are not reloaded live. The exceptions are the GTK
latency Apply/Reset controls.

**Full reference:**

- [docs/CONFIGURATION.md](CONFIGURATION.md) — the complete
  catalog and detailed behaviour notes (734 registered settings);
- [docs/config/README.md](config/README.md) —
  shared rules and one page per section (`wiki/Configuration-*.md`);
- [docs/config/RECOMMENDATIONS.md](config/RECOMMENDATIONS.md) — what to change first and what to
  leave alone;
- [`config.example.json`](config.example.json) — every setting at its
  default (regenerate with `python -B tools/example_config.py --write`).

### Settings that have no effect or accept only `false`

Recognised (no "unknown key" errors), but they do not work as their
names suggest:

| Setting | Behaviour |
| --- | --- |
| `APP.SEPARATE_BOOLEAN` | Only `false` accepted; `true` rejected at startup. |
| `DBUS.AGENT_PROCEED_ON_FAILURE` | Only `false` accepted; `true` rejected at startup. |
| `APP.DEFAULT_RETRY_INTERVAL` | No effect. Use `APP.RETRY_DELAY`, `RECONN.*`. |
| `APP.MAX_TIMEOUT` | No effect. No limit on first-connection duration. |
| `APP.JOIN_TIMEOUT`, `APP.SHUTDOWN_JOIN_TIMEOUT` | No effect. Each service has its own join timeout. |
| `ASHA.TERMINATE_GRACE`, `ASHA.TERMINATE_POLL` | No effect. Use `ASHA.SHUTDOWN_GRACE_TIMEOUT`, `ASHA.TERMINATE_WAIT_TIMEOUT`, `ASHA.KILL_POLL_INTERVAL`. |
| `PROCESS.REAP_MAX_ITER`, `PROCESS.REAP_SLEEP` | No effect. No process-cleanup loop uses them. |

## GUI

`asha-manager` hosts the GTK4 window in-process when `GTK.ENABLED` is
on (`--gtk-ui`; run with `--no-gtk-ui` for headless). With no
configured aids it opens the first-run setup view (discovery
explanation, candidate roles, explicit confirmation, safe pairing,
canonical save) and transitions to the normal management grid in the
same window/backend. Closing the window keeps the background session
running; a second invocation (or the configured reopen signal, `SIGUSR1`
by default) reopens it. **Quit ASHA Manager** in the window or
`SIGTERM`/`SIGINT` performs orderly full shutdown (discovery stopped,
BlueZ/D-Bus registrations released, sink stopped/detached, lock
released). These lifecycle paths are verified under Xvfb.

Details: [docs/USER_GUIDE.md](USER_GUIDE.md).

## CLI

`asha-manager --help` is concise; `asha-manager --help-advanced` lists
every registered setting and compatibility alias. The full argument
reference: [docs/CLI_REFERENCE.md](CLI_REFERENCE.md).

Key runtime flags:

| Flag | Effect |
| --- | --- |
| `--config PATH` | Config file; default path generated on first run; explicit missing path is a config error. |
| `--use-dbus` | Use the native D-Bus backend (the production path). |
| `--gtk-ui` / `--no-gtk-ui` | Enable GTK setup/management or run headless. |
| `--primary-device NAME` / `--secondary-device NAME` | CLI-only device configuration (repeatable). |
| `--manual-pairing` | Shared bounded manual Pair/Connect workflow. |
| `--diagnose` / `--diagnose-json` | Read-only diagnostics. |
| `--lock-dir PATH` | Directory for the single-instance run lock. |
| `--help` / `--help-advanced` | Concise help / complete option surface. |

## Testing

```bash
cd asha-rust
cargo test --workspace          # unit + integration (mock bus, Xvfb GUI)
```

The current full-suite result is recorded in
[docs/TESTING.md](TESTING.md), including the known
environment-dependent flakes and which categories need a live PipeWire
server or physical Bluetooth hardware. Mock-based tests are the norm;
hardware-dependent checks are explicitly separated and not claimed as
passing.

Documentation consistency validators:

```bash
python -B tools/doc_check.py                  # all Markdown vs registry + paths
python -B tools/example_config.py --check     # config.example.json vs registry
python -B asha-rust/scripts/extract_registry.py --verify
```

## Troubleshooting

Symptom-first guide: [docs/TROUBLESHOOTING.md](TROUBLESHOOTING.md)
and [docs/config/RECOMMENDATIONS.md](config/RECOMMENDATIONS.md). Common causes: adapter not
powered, BlueZ not exporting the device object, PipeWire sink not
found (`ASHA.TARGET_DIR`), stale run locks, GTK backend selection on
minimal systems.

## Known limitations

- **No real-device verification** is recorded for any version of this
  code. The tests are mock-based. See
  [HARDWARE_SUPPORT](HARDWARE_SUPPORT.md).
- **Configurability is not finished.** The no-effect settings listed
  above are unresolved: each must be wired to a real operation or
  retired.
- **The final save at shutdown can race late updates.** There is no
  global shutdown deadline or write barrier.
- A timeout or missing reply on a GATT write or pairing means the
  outcome is **unknown**; the app does not repeat it automatically.
- `CONTROLLER.RESTART_ENABLED` and `CONTROLLER.OFF_ON_EXIT` affect
  Bluetooth **system-wide**. Both are off by default.
- `APP.PAIR_TRUST_ALL` (default `true`) automatically pairs and trusts
  any device whose advertised name matches your device lists, and
  names can be spoofed. List your own devices' MAC addresses in
  `APP.PAIR_TRUST_MACS` to limit it to them, or set it to `false` once
  your devices are paired.
- The automated GUI and lifecycle tests are sensitive to a loaded
  machine: when `pactl` is on `PATH` but no PulseAudio/PipeWire server
  is reachable, the audio-start sequence can stall until its
  per-command timeout (the sequence itself runs on a background
  thread; the symptom is a slow first audio start, not a crash). See
  docs/TESTING.md.

## Contributing

See [CONTRIBUTING.md](../CONTRIBUTING.md) for the workflow, code layout,
and the documentation-consistency requirements (all Markdown is
validated against the settings registry; PRs that change settings must
regenerate `config.example.json`).

## License

AGPL-3.0-or-later (see [LICENSE](../LICENSE)). The workspace manifests
declare `license = "AGPL-3.0-or-later"`; the `LICENSE` file carries
the standard GNU Affero General Public License v3 text with the
project copyright line. Copyright (C) 2026 Ja4e. Third-party
components keep their own notices — the vendored sink's Unlicense
base and the G.722 public-domain/CMU notices — and the one bundled
audio asset (`sounds/asha_chime.wav`) is project-authored MIT — see
[docs/THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).

## Documentation index

| Document | Use it for |
| --- | --- |
| [docs/INSTALLATION.md](INSTALLATION.md) | Distribution packages, dependencies, install/uninstall |
| [docs/BUILDING.md](BUILDING.md) | Toolchain, debug/release builds, C++ fallback, reproducible build |
| [docs/USER_GUIDE.md](USER_GUIDE.md) | Running, GUI lifecycle, device flow, recovery, shutdown |
| [docs/CONFIGURATION.md](CONFIGURATION.md) | Every setting: catalog, defaults, precedence, aliases |
| [docs/CLI_REFERENCE.md](CLI_REFERENCE.md) | Every command-line argument |
| [docs/TROUBLESHOOTING.md](TROUBLESHOOTING.md) | Symptom-first diagnosis |
| [docs/ARCHITECTURE.md](ARCHITECTURE.md) | Crate layout, lifecycle, subsystems |
| [docs/PROTOCOL.md](PROTOCOL.md) | ASHA GATT protocol notes as implemented here |
| [docs/AUDIO_PIPELINE.md](AUDIO_PIPELINE.md) | G.722, the sink, the combiner, latency |
| [docs/BLUEZ.md](BLUEZ.md) | BlueZ/D-Bus integration details |
| [docs/TESTING.md](TESTING.md) | Test categories, commands, current results |
| [docs/DEVELOPMENT.md](DEVELOPMENT.md) | Contributor guide: layout, validators, release steps |
| [docs/COMPATIBILITY.md](COMPATIBILITY.md) | Distributions, desktop stacks, ASHA device classes |
| [docs/HARDWARE_SUPPORT.md](HARDWARE_SUPPORT.md) | Verification status per hardware gate |
| [wiki/](config/RECOMMENDATIONS.md) | Configuration wiki (one page per section) |
