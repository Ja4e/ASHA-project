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
> [HARDWARE_SUPPORT](docs/HARDWARE_SUPPORT.md) for what is known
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
[docs/INSTALLATION.md](docs/INSTALLATION.md). Build details and the
reproducible-build procedure: [docs/BUILDING.md](docs/BUILDING.md).

## Installation and building

Release packages and the source archive are published on
[GitHub Releases](https://github.com/Ja4e/ASHA-project/releases). Build
from source:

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

See [docs/BUILDING.md](docs/BUILDING.md) for the environment variables
needed on minimal systems, the C++ fallback sink build, and the
verification steps.

## Repository layout

The Rust workspace lives under `asha-rust/` rather than the repository
root: the root also carries the vendored C++ fallback sink
(`native/`), the documentation tree (`docs/`, including the
configuration reference under `docs/config/`), the validation tooling
(`tools/`) and the generated sample configuration. Build from
`asha-rust/` (all commands in [docs/BUILDING.md](docs/BUILDING.md)
assume that working directory; CI uses the same path).

[`config.example.json`](config.example.json) lives at the root — the
full generated reference (every setting at its default), validated
against the registry. [`config.minimal.example.json`](config.minimal.example.json)
is a short, readable starting point using the canonical nested keys.
Regenerate the full reference with
`python -B tools/example_config.py --write`. Your own configuration
is not tracked.

## Quick start

1. **First run needs no configuration file.** If
   `~/.config/asha_manager/config.json` is missing, ASHA Manager
   creates a minimal valid default there (private `0700` parent
   directories, `0600` file, atomic creation; an existing file is
   never overwritten and a malformed file is never replaced). The
   canonical device keys are nested:
   `APP.SESSION.DEVICES.PRIMARY_DEVICES` and
   `APP.SESSION.DEVICES.SECONDARY_DEVICES`; the older
   `APP.PRIMARY_DEVICES` / `APP.SECONDARY_DEVICES` spellings remain
   accepted compatibility aliases.

   Start the guided setup (GTK4):

   ```bash
   asha-manager --gtk-ui --use-dbus
   ```

   The setup view explains discovery, lists only compatible ASHA
   hearing aids (ASHA advertisement or GATT-verified — other Bluetooth
   devices are ignored), lets you select aids and assign
   **Left**, **Right**, or **Monaural** roles, and asks for explicit
   confirmation before pairing through the shared bounded manual
   pairing workflow and saving the selected Bluetooth identities. It
   then transitions to the normal management window using the same
   process and backend.

   Or configure entirely from the CLI (no JSON editing needed):

   ```bash
   asha-manager --use-dbus --no-gtk-ui \
     --primary-device "LeftAid" --secondary-device "RightAid"
   ```

   Startup diagnostics always state the checked config path, whether a
   default was generated, the next action, and the GTK setup command.
   A missing explicit `--config PATH` file remains a config error.
   A `./config.json` is **not** picked up automatically.

2. **Editing the file instead:** start from
   [`config.minimal.example.json`](config.minimal.example.json) for the
   ordinary keys, or [`config.example.json`](config.example.json) for
   the complete reference. Besides advertised-name fragments, the
   canonical device lists accept exact Bluetooth MAC addresses (the
   GUI setup saves identities this way). Audio targets (combiner only)
   must match names in `pactl list short sinks` exactly.

3. **If it exits immediately with `Config error: …`,** the startup
   check rejected a value. It lists every problem at once and runs
   before any Bluetooth or audio change. Fix the named setting and run
   again.


## Translations

ASHA Manager is translatable through standard gettext catalogs — no
special tooling on the translator's side:

```sh
cp po/asha-manager-gui.pot po/fr.po     # the GUI strings
cp po/asha-manager-logs.pot po/fr-logs.po   # (or merge both into fr.po)
# fill the msgstr lines, add "fr" to po/LINGUAS, then:
python3 tools/compile_po.py             # → dist/locale/fr/LC_MESSAGES
```

The runtime resolves the language from `APP.LANGUAGE` (config),
`ASHA_LANGUAGE`, or the desktop locale (`LANGUAGE`/`LC_MESSAGES`),
and falls back to English for any missing entry — a half-translated
catalog never breaks the app. Dynamic log lines (with device names,
MACs, paths) intentionally stay English: see the policy in
`po/README.md`.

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

- [docs/CONFIGURATION.md](docs/CONFIGURATION.md) — the complete
  catalog and detailed behaviour notes (737 registered settings);
- [docs/config/README.md](docs/config/README.md) —
  shared rules and one page per section (`wiki/Configuration-*.md`);
- [docs/config/RECOMMENDATIONS.md](docs/config/RECOMMENDATIONS.md) — what to change first and what to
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
configured aids the window opens the first-run setup view (discovery
explanation, candidate list, roles, confirmation, configuration
diagnostics, and Start/Stop/Retry discovery); after confirmation it
transitions to the normal management grid in the same window and
backend. The window offers per-side latency Apply/Reset and manual
GATT volume.

**Window design (`GTK.DESIGN`):** `"original"` (the default) is the
ported C++ management design with the first-run setup flow;
`"legacy"` is the earlier compact Rust window. A fresh install with
nothing configured always opens the setup view regardless of the
setting. Switch with `"GTK": {"DESIGN": "legacy"}` in the config,
`ASHA_GTK_DESIGN=legacy`, or `--gtk-design legacy`. The setting is
resolved when the GUI is built, so a config edit takes effect on the
next start (config files are not reloaded live).

**Reconnect authentication timeouts:** a bonded aid that was reset or
re-batteried forgot this host's key and fails every reconnect with an
authentication timeout — the auto-authorize agent cannot repair a
broken bond. `RECONN.BOND_RECOVERY_ENABLED` (default on) removes the
stale bond and re-pairs automatically when the evidence confirms a
lost key; see [docs/CONFIGURATION.md](docs/CONFIGURATION.md) for the
policy.

**Window lifecycle:** closing the window (or the window manager close
button) keeps the background session alive; a second `asha-manager`
invocation (or the configured reopen signal, `SIGUSR1` by default)
reopens it. The window and setup page provide an explicit **Quit ASHA
Manager** button (or send `SIGTERM`/`SIGINT`) for orderly full
shutdown: discovery is stopped, BlueZ/D-Bus registrations are released,
the sink is stopped/detached per configuration, the GUI thread joins,
and the single-instance lock is released. These lifecycle paths are
verified under Xvfb by automated tests.

Details: [docs/USER_GUIDE.md](docs/USER_GUIDE.md).

## CLI

`asha-manager --help` is concise and shows the common first-run,
setup, device, GUI, diagnostics and locking flags.
`asha-manager --help-advanced` lists every option, including every
registered setting in both spellings and compatibility aliases; no
configuration option was removed. The full argument reference:
[docs/CLI_REFERENCE.md](docs/CLI_REFERENCE.md).

Key runtime flags:

| Flag | Effect |
| --- | --- |
| `--config PATH` | Config file; the default path is generated on first run and no `./config.json` is auto-discovered. An explicit missing path is a config error. |
| `--use-dbus` | Use the native D-Bus backend (the production path). |
| `--gtk-ui` / `--no-gtk-ui` | Enable the GTK setup/management window or run headless. |
| `--primary-device NAME` / `--secondary-device NAME` | CLI-only device configuration (repeatable; exact MAC addresses also accepted). |
| `--manual-pairing` | Use the shared bounded manual Pair/Connect workflow for connection dispatch (one attempt per MAC, fail-closed unknown state, actual-connected confirmation). |
| `--diagnose` / `--diagnose-json` | Read-only diagnostic report. |
| `--lock-dir PATH` | Directory for the single-instance run lock. |
| `--help` / `--help-advanced` | Concise help / complete option surface. |

## Testing

```bash
cd asha-rust
cargo test --workspace          # unit + integration (mock bus, Xvfb GUI)
```

The current full-suite result is recorded in
[docs/TESTING.md](docs/TESTING.md), including the known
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

Symptom-first guide: [docs/TROUBLESHOOTING.md](docs/TROUBLESHOOTING.md)
and [docs/config/RECOMMENDATIONS.md](docs/config/RECOMMENDATIONS.md). Common causes: adapter not
powered, BlueZ not exporting the device object, PipeWire sink not
found (`ASHA.TARGET_DIR`), stale run locks, GTK backend selection on
minimal systems.

## Known limitations

- **Real-device verification is partial.** The automated tests are
  mock-based; the separate recorded validation covers one ASHA hearing
  aid on one Linux/BlueZ/PipeWire host with the limits listed at the top
  of this file. See [HARDWARE_SUPPORT](docs/HARDWARE_SUPPORT.md).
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

See [CONTRIBUTING.md](CONTRIBUTING.md) for the workflow, code layout,
and the documentation-consistency requirements (all Markdown is
validated against the settings registry; PRs that change settings must
regenerate `config.example.json`).

## License

AGPL-3.0-or-later (see [LICENSE](LICENSE)). The workspace manifests
declare `license = "AGPL-3.0-or-later"`; the `LICENSE` file carries
the standard GNU Affero General Public License v3 text with the
project copyright line. Copyright (C) 2026 Ja4e. Third-party
components keep their own notices — the vendored sink's Unlicense
base and the G.722 public-domain/CMU notices — and the one bundled
audio asset (`sounds/asha_chime.wav`) is project-authored MIT — see
[docs/THIRD_PARTY_LICENSES.md](docs/THIRD_PARTY_LICENSES.md).

## Documentation index

| Document | Use it for |
| --- | --- |
| [docs/INSTALLATION.md](docs/INSTALLATION.md) | Distribution packages, dependencies, install/uninstall |
| [docs/BUILDING.md](docs/BUILDING.md) | Toolchain, debug/release builds, C++ fallback, reproducible build |
| [docs/USER_GUIDE.md](docs/USER_GUIDE.md) | Running, GUI lifecycle, device flow, recovery, shutdown |
| [docs/CONFIGURATION.md](docs/CONFIGURATION.md) | Every setting: catalog, defaults, precedence, aliases |
| [docs/CLI_REFERENCE.md](docs/CLI_REFERENCE.md) | Every command-line argument |
| [docs/TROUBLESHOOTING.md](docs/TROUBLESHOOTING.md) | Symptom-first diagnosis |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | Crate layout, lifecycle, subsystems |
| [docs/PROTOCOL.md](docs/PROTOCOL.md) | ASHA GATT protocol notes as implemented here |
| [docs/AUDIO_PIPELINE.md](docs/AUDIO_PIPELINE.md) | G.722, the sink, the combiner, latency |
| [docs/BLUEZ.md](docs/BLUEZ.md) | BlueZ/D-Bus integration details |
| [docs/TESTING.md](docs/TESTING.md) | Test categories, commands, current results |
| [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) | Contributor guide: layout, validators, release steps |
| [docs/COMPATIBILITY.md](docs/COMPATIBILITY.md) | Distributions, desktop stacks, ASHA device classes |
| [docs/HARDWARE_SUPPORT.md](docs/HARDWARE_SUPPORT.md) | Verification status per hardware gate |
| [wiki/](docs/config/RECOMMENDATIONS.md) | Configuration wiki (one page per section) |
