# Configuration Reference

Navigation and shared rules for **737 registered settings across 37 section pages**.
Counts below reflect the current generated registry (`asha-rust/crates/asha-config/src/registry.json`) catalog. Every
per-key entry's description, Values line, default, CLI flag and environment name
matches the generated registry (`tools/doc_check.py` and
`tools/example_config.py --check` are the gates that enforce this).
For the full catalog in one file see
[CONFIGURATION.md](../CONFIGURATION.md). Not every setting has an active consumer.

[Documentation index](../README.md) · [Recommendations](RECOMMENDATIONS.md) · [Canonical names and compatibility](HIERARCHY.md)

Each section now has its own page; the full setting blocks are not duplicated here.

## Quick start

Normally edit **`~/.config/asha_manager/config.json`**. Override only the settings
you need. A missing default file is generated on first run as a minimal valid
canonical config; existing/malformed files are never replaced. The repository's
[`config.minimal.example.json`](../../config.minimal.example.json) is a short
canonical example, [`config.example.json`](../../config.example.json) is the full
generated reference, and the application does not automatically discover
`./config.json`. Select another file with `--config /path/config.json` (or
`--app-config-path`). `ASHA_APP_CONFIG_PATH` takes precedence over that
command-line selection.

Example: enable the GTK controls and native D-Bus connection-scoped manual GATT
resolution, retaining all other resolved settings:

```json
{
  "BT": {
    "USE_DBUS": true
  },
  "GTK": {
    "ENABLED": true,
    "GATT": {
      "RESOLUTION_STRATEGY": "connection_scoped_cache"
    }
  }
}
```

Merge this example into your installed configuration; it is not a complete device
or audio setup. Restart after editing it. To return to the default resolution
strategy, choose `fresh_per_write`.

Equivalent additions to your existing launch command:

```bash
--use-dbus --gtk-enabled --gtk-gatt-resolution-strategy connection_scoped_cache
```

Or set the strategy through the environment, with native D-Bus enabled separately:

```bash
export ASHA_GTK_GATT_RESOLUTION_STRATEGY=connection_scoped_cache
```

### Precedence and aliases

**ENV > CLI > loaded JSON > DEFAULTS** for initial configuration. Registered
`false` and zero values remain real values; they do not mean “use a fallback.”
Setting [`ENV.CLI_OVER_ENV`](env.md) to `true` swaps only the first two tiers
(**CLI > ENV > loaded JSON > DEFAULTS**); it and `ENV.PREFIX` always resolve ENV > CLI.
Session overlays are separate runtime edits, not a second file-loading system.

- The reference lists canonical CLI flags and environment names. Existing short
  and legacy CLI aliases remain available through `--help-advanced` (normal
  `--help` is the concise common-option view).
- Nested legacy GATT JSON aliases take priority over corresponding flat uppercase
  spellings **within the JSON tier only**; ENV and CLI still win. Prefer one
  spelling per setting rather than conflicting duplicates.
- `SCAN.ON_CMD` is a compatibility alias of `SCAN.COMMAND`. At the same source
  tier, `SCAN.COMMAND` wins; precedence across source tiers remains unchanged.
- `ENV.DELAY_SECONDS_KEY` is the supported custom environment name for connection
  delay; the trace gate has its own `ENV.DBUS_TRACE_KEY` override.

## Value formats

The **Default** block under each entry is the setting's value, not a complete
configuration file. Put it under the matching nested section in your JSON.
Python's dynamic per-user lock-directory default is explicitly labeled rather
than replaced with the documentation machine's UID.

| Type | How to supply it |
| --- | --- |
| Boolean | JSON `true` / `false`; ENV `true/false`, `1/0`, `yes/no`, `on/off`; canonical CLI `--section-option` / `--no-section-option`. Python source uses `True` / `False`. |
| Integer or number | Use ordinary finite numbers. Prefer plain integer text for exact counts; see the `ASHA.READ_BUF_SIZE` precision caveat. |
| String | Quote and escape it in JSON. Protocol tokens must match the external tool or service. |
| List | JSON arrays are recommended. Simple CLI/ENV lists may also be comma-separated. |
| Command array | A list of argv tokens, **not shell syntax**. Preserve spaces inside a token when necessary. |
| Command matrix | An array of argv arrays; use JSON syntax rather than a comma-separated string. |
| Dictionary | A JSON object. `SNAP.THREAD_ROLE_MAP` is an opaque mapping: its member names are data, not separately registered options. |
| Regex | A Python regular expression, escaped as a JSON string. Compilation alone does not guarantee the expected capture layout. |

Durations are **seconds** unless stated otherwise; latency is **milliseconds**,
read-buffer sizes are **bytes**, and log excerpts are **characters**. Entry-specific
notes take precedence. Validation fields report current schema constraints—not a
promise that arbitrary unbounded values are sensible or supported by hardware.

### Numeric wrappers

Only settings marked **numeric wrapper** accept these forms:

| Form | Meaning |
| --- | --- |
| `2.0`, `"2.0"`, `"static:2.0"` | Fixed numeric value; observe any string-only restriction on the entry. |
| `"random:1.0,3.0"` or `"random:1.0-3.0"` | Random sample from a range. |
| `"random:[1,2,3]"` | Random selection from the listed choices. |

Integer range endpoints produce integer samples; decimal endpoints allow fractional
seconds. All endpoints/choices must satisfy the setting's validation constraints.
Sampling occurs when the consumer calls `.get()`, often at construction—not
necessarily once per operation.

## Restart, persistence and safety

- **Restart after ordinary configuration edits.** There is no configuration-file
  watcher or general hot reload. Strategy, UUID, protocol and process settings
  must not be treated as live switches.
- GTK latency Apply/Reset is an established live path. Reset restores resolved
  startup values, not factory defaults and not a fresh disk reread.
- JSON saving, lock-state persistence, in-memory session overlays and ASHA child
  process survival are separate controls. They do not form one atomic transaction.
- **RESERVED/UNWIRED**, **STORED ONLY**, and **IGNORED COMPATIBILITY KEY** labels
  identify settings that must not be relied on as operational controls. No new
  consumer or alias is implied by their names.
- Timeouts are operation-specific. Bounded joins do not prove all producers have
  stopped. The existing final-shutdown save can race late updates (the known F3
  limitation); this documentation does not fix that behavior.
- Backend confirmation is **not physical Bluetooth/audio success or readback**.
  Neither manual GATT strategy automatically repeats an uncertain write.
- The application's `CONFIGURATION.md` provides additional migration and
  persistence discussion. This page is an offline reference; publishing it does
  not change application configuration.

## Settings index

### Startup and everyday settings

| Section | What it covers | Settings |
| --- | --- | ---: |
| [APP](app.md) | Device selection, capacity, application policy and budgets | 96 |
| [ASHA_CONTROL](asha_control.md) | ASHA AudioControlPoint Start/Stop writes, driven by the observed asha_pipewire_sink PipeWire stream state (opcodes 0x01/0x02). | 20 |
| [GTK](gtk.md) | Manual GATT and window controls | 69 |
| [GTK_APP](gtk_app.md) | Desktop application identity | 1 |
| [HARDWARE_PROFILES](hardware_profiles.md) | Optional hardware-matched configuration profiles (sysfs discovery, separate profile file, validated inventory cache) | 4 |
| [AUDIO](audio.md) | Sink routing, channels and latency | 65 |
| [GATT](gatt.md) | Automatic characteristic writes | 18 |
| [PERSIST](persist.md) | Save and restoration gates | 3 |
| [BLACKLIST](blacklist.md) | Discovery name exclusions | 1 |

### Bluetooth, discovery and recovery

| Section | What it covers | Settings |
| --- | --- | ---: |
| [BT](bt.md) | Backend selection, setup and advertisements | 31 |
| [REMOVAL](removal.md) | Optional policies for removing a hearing device from BlueZ at application exit or after explicitly configured failure conditions. | 5 |
| [RETRY](retry.md) | Independent retry policies for the three GATT write operations that support one: the automatic volume trigger poke (RETRY. | 15 |
| [SCAN](scan.md) | Discovery stream and enumeration | 11 |
| [MONITOR](monitor.md) | Connection-health checks | 6 |
| [RECONN](reconn.md) | Secondary reconnect policy | 21 |
| [DELAY](delay.md) | Post-connection delay gate | 5 |
| [DELAYS](delays.md) | Master no-delays switch for retry and connection pacing | 1 |
| [CONTROLLER](controller.md) | Opt-in Bluetooth-wide rfkill recovery | 17 |
| [MANUAL_PAIR](manual_pair.md) | Single-request manual pairing | 2 |
| [STARTUP](startup.md) | Explicit Bluetooth-enable preflight | 12 |

### Transport and caching

| Section | What it covers | Settings |
| --- | --- | ---: |
| [DBUS](dbus.md) | Native transport, operation budgets and interfaces | 76 |
| [BTP](btp.md) | bluetoothctl transaction pool | 40 |
| [PP](pp.md) | Persistent subprocess I/O | 15 |
| [CMD](cmd.md) | Cached command execution and helper-output codec | 6 |
| [BT_CACHE](bt_cache.md) | Known-device enumeration cache | 4 |

### Audio health and sink lifecycle

| Section | What it covers | Settings |
| --- | --- | ---: |
| [PL](pl.md) | Packet-loss-driven latency policy | 17 |
| [ASHA](asha.md) | External sink process lifecycle | 52 |
| [ASHA_BUILD](asha_build.md) | Source/build tools and paths | 17 |
| [CLEANUP](cleanup.md) | Existing-process cleanup identifiers | 2 |

### Internal formats and diagnostics

| Section | What it covers | Settings |
| --- | --- | ---: |
| [LOCK](lock.md) | Single-instance ownership and saved lock state | 18 |
| [LOG](log.md) | Logging presentation | 25 |
| [REGEX](regex.md) | Protocol parsing expressions | 13 |
| [PARSER](parser.md) | ASHA output framing and markers | 12 |
| [ENV](env.md) | Environment compatibility, trace controls and CLI/ENV source order | 11 |
| [FORWARDING_HOLD](forwarding_hold.md) | Coordination of the asha_pipewire_sink forwarding gate with the ASHA stream-control engine | 15 |
| [SNAP](snap.md) | Diagnostic thread-role labels | 7 |
| [PROCESS](process.md) | Compatibility wait-budget names (2) and reserved reap controls (2) | 4 |

## Publishing

These pages are maintained in the repository under `docs/config/` and validated against the settings registry by `tools/doc_check.py`.

