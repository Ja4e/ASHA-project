# Documentation index

User-facing and developer documentation for asha_manager.

## Start here

| Document | For |
| --- | --- |
| [../README.md](../README.md) | Project overview, verification status, quick start |
| [INSTALLATION.md](INSTALLATION.md) | Packages, dependencies, install/uninstall |
| [BUILDING.md](BUILDING.md) | Toolchain, builds, sink discovery, reproducible build |
| [USER_GUIDE.md](USER_GUIDE.md) | Running, GUI, device flow, recovery, shutdown |
| [CONFIGURATION.md](CONFIGURATION.md) | Every setting: catalog, defaults, precedence, aliases |
| [CLI_REFERENCE.md](CLI_REFERENCE.md) | Every command-line argument |
| [TROUBLESHOOTING.md](TROUBLESHOOTING.md) | Symptom-first diagnosis |

## Deeper topics

| Document | For |
| --- | --- |
| [ARCHITECTURE.md](ARCHITECTURE.md) | Crates, lifecycle, decision core, subsystems |
| [BLUEZ.md](BLUEZ.md) | BlueZ/D-Bus integration: registrations, connection path, errors |
| [PROTOCOL.md](PROTOCOL.md) | ASHA GATT usage, G.722 mode, volume, control points |
| [AUDIO_PIPELINE.md](AUDIO_PIPELINE.md) | Sink, combiner, latency, packet-loss policy |
| [TESTING.md](TESTING.md) | Test categories, commands, current results, honest gaps |
| [DEVELOPMENT.md](DEVELOPMENT.md) | Contributor workflow, validators, release steps |
| [COMPATIBILITY.md](COMPATIBILITY.md) | Distributions, desktop stacks, device classes |
| [HARDWARE_SUPPORT.md](HARDWARE_SUPPORT.md) | Hardware verification status (H1–H6: all unverified) |

## Reference material

- [hardware_profiles.md](hardware_profiles.md) — known hardware
  profiles.
- [startup_volume.md](startup_volume.md),
  [stream_events_protocol.md](stream_events_protocol.md),
  [vendored_sink_source.md](vendored_sink_source.md),
  [forwarding_hold.md](forwarding_hold.md) — behaviour notes for the
  referenced subsystems.
- [config/](config/README.md) — the configuration wiki: one page per
  settings section, generated and validated from the registry.

The historical phase reports, verification logs and pre-migration
architecture pages that used to live under `docs/archive/`,
`docs/audits/` and `docs/architecture/` were removed in the
documentation consolidation; the git history retains them. The current
documents above describe the current implementation.
