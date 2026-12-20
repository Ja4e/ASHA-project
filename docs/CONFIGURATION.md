# Configuration reference

## Start here: which file do I edit?

**First-run note:** a recoverable first run with no device names and
GTK disabled no longer exits with code 3. If the default config file is
missing, the application creates a minimal valid config atomically at
**`~/.config/asha_manager/config.json`** (created parent directories
mode `0700`, file mode `0600`; existing files are never overwritten and
malformed existing files are never replaced). Startup diagnostics name
the checked path, whether a default was generated, the next action, and
how to launch GTK setup (`asha-manager --gtk-ui`). Use `--gtk-ui` for
the guided discovery/selection/pairing flow, or configure from the CLI
(`--primary-device` / `--secondary-device`).

**The repository `config.json` is a personalized sample, not factory defaults.**
It contains personal device names and audio targets, enables packet-loss handling,
disables latency persistence, and enables ASHA process survival on exit. Review
those choices before explicitly copying or selecting it. Its GATT block now uses
one spelling per setting; compatibility spellings remain accepted by the resolver.

Normally edit **`~/.config/asha_manager/config.json`**. The application loads that
file if it exists (and generates the minimal default when it is absent). It does
**not** discover `./config.json` in the current directory.
To select another file use `--config /path/config.json` (or `--app-config-path`).
`ASHA_APP_CONFIG_PATH` overrides either CLI spelling in the default namespace.
The ENV names shown in this document assume `ENV.PREFIX="ASHA_"`; see the
`ENV.PREFIX` notes below for custom namespaces and fixed/explicit-name exceptions.
An explicit missing or unreadable file is a config error.

The canonical nested device keys are
`APP.SESSION.DEVICES.PRIMARY_DEVICES` and
`APP.SESSION.DEVICES.SECONDARY_DEVICES` (the older
`APP.PRIMARY_DEVICES` / `APP.SECONDARY_DEVICES` JSON spellings remain
accepted compatibility aliases; see the catalog table below). A small
ordinary-user file is in the repository as
[`config.minimal.example.json`](../config.minimal.example.json);
the full generated reference remains
[`config.example.json`](../config.example.json):

```json
{
  "APP": {
    "SESSION": {
      "DEVICES": {
        "PRIMARY_DEVICES": ["Your primary device name"],
        "SECONDARY_DEVICES": ["Your secondary device name"]
      }
    }
  },
  "BLUETOOTH": {"DBUS": {"USE_DBUS": true}},
  "UI": {"APPLICATION": {"ENABLED": true}},
  "AUDIO": {"LATENCY": {"LAT1": 34, "LAT2": 0}},
  "GATT": {"VOLUME_VALUE": "0xff"}
}
```

Device entries are advertised-name fragments (case-sensitive substring
match, preserving the existing semantics) or exact Bluetooth MAC
addresses (case-insensitive; the GUI setup saves selected identities as
MACs). The canonical keys and compatibility aliases are both accepted;
the minimal example uses only canonical nested names.

This is an editing example, not a promise that device names or audio targets match
your system. JSON has no comments. Consult the sections below rather than adding
unrecognized comment keys to the runtime file.

### What to customize first

| Group | Examples | When effective |
|---|---|---|
| Normal user configuration | Device names, GTK/audio enable, latencies, automatic GATT values, persistence choices | Startup; latency Apply/Reset also works live |
| Advanced configuration | GATT repetitions/UUIDs, reconnect backoff, device caps, operation budgets, controller recovery | Normally restart the application |
| Compatibility aliases | `--lat1`, `--connection-delay`, nested `GATT.Volume.Value`, `SCAN.ON_CMD` | Same source tiers; see conflict rules |
| Internal/debug tuning | Regexes, command verbs/argument arrays, parser markers, logging formats/colors, thread diagnostics | Restart; change only with consumer knowledge |

`asha-manager --help` is concise and covers the common options;
`asha-manager --help-advanced` prints the complete option surface,
including advanced settings and every compatibility alias. **No
options or aliases were removed.** The complete catalog below also
retains reserved/unwired options. Their presence is not a claim that
every option has an operational consumer; see the explicit unresolved
list below.

### Live edits, Reset, restart and precedence

Only the currently wired latency controls are established live application paths.
The button **Reset to startup** restores the underlying resolver's ENV/CLI/loaded
JSON/default values, not factory defaults and not a fresh disk reread. A session
overlay is in-memory configuration, not a general consumer reconfiguration system.
There is no automatic config-file watcher. Restart to apply ordinary file edits.
Generic LIVE application fails when no updater exists or it fails. For latency
changes, `applied_live=True` means an active audio consumer accepted the requested
pair (including a successful no-op); it does not confirm optional JSON persistence
or physical audio output. With audio disabled, the null consumer reports latency
application unsupported and the handler leaves RuntimeState unchanged. Ordinary
GUI latency controls remain hidden in that mode.
A backend-restart classification alone does not rebuild every cached settings object.

Saved latency restoration remains conditional: resolved startup values seed lock
state, and only enabled restoration of valid saved latency replaces that seed.
Disabled restoration or missing/invalid state retains the resolved startup value.
Session latency edits then apply to the running state. Automatic adjustments update
that same authoritative RuntimeState before lock-state and config-save consumers.
The following rollback guarantees apply to the production AudioCombinerManager.
Unmarked legacy latency setters are unsupported: the handler requires the consumer
to own authoritative publication and recovery, and never prepublishes RuntimeState.
On a loopback application error, both sink targets return to the last successful
latencies; RuntimeState, combiner latency and lock latency are not committed to the
rejected pair. Already-touched loopbacks are restored on a best-effort basis. If
restoration itself fails, it is logged and marked pending; the monitor uses only
authoritative targets, and a later application of the old pair cannot incorrectly
short-circuit. This is internal consistency, not a guarantee that a failing audio
server physically completed rollback. The original application error remains visible.

GTK Apply/Reset submits one latency pair, committing its session overlay only on
success. On failure the previous overlay (including absent entries) remains intact
and controls reflect authoritative runtime values. Automatic request events are not
used as proof of application; the UI refreshes from RuntimeState. Successful
automatic application emits post-commit ConfigChanged receipts so an early GTK
request callback cannot leave the display stale. The legacy
no-handler event-only embedding path has no success receipt and does not commit an
optimistic overlay.

### GTK GATT characteristic resolution strategy

**Key:** `GTK.GATT.RESOLUTION_STRATEGY`  
**Allowed values:** `fresh_per_write`, `connection_scoped_cache`  
**Default:** `fresh_per_write` (preserves the existing GTK fresh-resolution behavior).

Edit the existing `~/.config/asha_manager/config.json` (merge this into your file):

```json
{
  "BT": {"USE_DBUS": true},
  "GTK": {"GATT": {"RESOLUTION_STRATEGY": "connection_scoped_cache"}}
}
```

Or add `--gtk-gatt-resolution-strategy connection_scoped_cache` to your existing
`--use-dbus` command. The environment equivalent is
`ASHA_GTK_GATT_RESOLUTION_STRATEGY=connection_scoped_cache`. Change the value to
`fresh_per_write` to return to the default. Normal ENV > CLI > JSON > DEFAULTS
precedence applies. Invalid values fail startup configuration validation. Cache
mode requires `BT.USE_DBUS=true` / `--use-dbus`; the bluetoothctl backend cannot
provide this D-Bus object cache and is rejected with that mode, not silently used
as a fallback. Existing bluetoothctl behavior is unchanged with the default mode.

**Restart the application after changing the strategy or the configured GTK
UUIDs.** The backend snapshots these settings at construction; there is no live
strategy switch or file reload. JSON stores the setting normally; latency saves
preserve it, and SessionConfig's existing save mechanism can persist its overlay.

| Mode | Resolution and GTK writes | Practical tradeoff |
|---|---|---|
| `fresh_per_write` | Every GTK write takes a fresh `GetManagedObjects` snapshot and resolves the selected Device1 and UUID/ownership chain before one WriteValue. No connection-cache entry is consumed or populated. | Extra lookup per click; keeps the previous fresh-target behavior. |
| `connection_scoped_cache` | BlueZ connection/readiness/object events initiate bounded asynchronous snapshots. Only a snapshot with Connected and ServicesResolved both true may populate paths for the configured `GTK.GATT.VOLUME_ID` / `VOLUME_SEC_ID`. Each GTK write uses a current cached path without another full lookup. | Avoids per-click enumeration; requires functioning D-Bus/GLib notifications and a successfully populated cache. |

A connection notification alone is not sufficient readiness. If properties are
unknown, a bounded async snapshot may observe them; it must confirm both true
before characteristic selection. Already-connected devices are discovered after
signal subscription at backend initialization, and after BlueZ/adapter recovery.
The configured UUID is still checked using the same service/device ownership
resolver as fresh mode. The prior address-rotation fix remains: an old tracked
address can use a previously observed Device1 binding, never a guessed MAC path
or a same-name device. The automatic ASHA GATT writer uses its existing separate
policy; this setting controls GTK manual D-Bus writes only.

**Cache invalidation:** disconnect; ServicesResolved loss; invalidation of either
readiness property; relevant Device1 address/readiness changes; device removal;
service/characteristic removal; UUID or service/device ownership changes; relevant
GATT additions; adapter power loss/unknown power state; BlueZ owner change;
backend reinitialization/close; and any cached WriteValue exception. Object
additions or a later readiness transition can resolve again. A reconnect always
gets a new generation and cannot inherit old readiness or characteristic entries.

**Late-result protection:** each request captures a backend epoch and a monotonic
per-device generation. Disconnect/relevant changes advance the generation; daemon
restart/reinitialization/close advances the epoch. A reply checks both before
processing and again before installation. Initial discovery snapshots also carry
per-device versions, so an old snapshot cannot resurrect a removed/new connection.
GTK receives a generation-tagged lease and checks it immediately before submitting
the write. This does not make remote Bluetooth state atomic: a connection can
still disappear after a write has been admitted.

**Missing/invalid cache:** GTK reports the request unconfirmed and sends no write.
A click does not perform a hidden fresh-resolution fallback or start a retry loop.
After a resolution failure or cached-write exception, a later qualifying lifecycle
event can repopulate the entry; otherwise reconnect/restart, or explicitly choose
fresh mode and restart. Without the existing GLib event delivery, cache mode stays
unavailable rather than using unverified old paths. Neither mode automatically
repeats a WriteValue after timeout, missing reply, or other uncertain result.
Existing explicitly configured repetitions remain subject to the controller's
stop-on-unconfirmed rule. Backend acceptance is not physical-volume readback.

### Compatibility and migration conflicts

- Nested GATT aliases remain supported and win over flat uppercase spellings
  **within JSON only**. Conflicting duplicate spellings produce a warning.
  ENV/CLI still override either file spelling. Prefer one spelling in a file.
- `SCAN.ON_CMD` routes to the existing `SCAN.COMMAND` consumer. At each source
  tier `SCAN.COMMAND` wins if both are supplied; ENV still outranks CLI/file.
- Legacy `Devices`/`global` migration preserves unrelated modern sections.
  Explicit modern values win over converted legacy values for the same setting.
  For example modern `AUDIO.LAT1=77` wins over legacy `AudioCombiner.Lat1=55`.
- Both delay CLI spellings use resolved numeric seconds. The historical positive
  seconds-only ENV/CLI enable shorthand remains when no enable switch is supplied.
  An explicit `DELAY.CONNECTION_ENABLED` value, including false, is authoritative.
  `ENV.DELAY_SECONDS_KEY` remains the supported custom delay environment name.

### Timing and volume meanings

- `GATT.FREQUENCY_INT` means **repetitions**, not Hz. With increment mode and
  duration 0.3 s, the waits before successive writes are **0.3, 0.6, 0.9 s**:
  **1.8 s total configured waiting**, plus write execution time. Earliest write
  offsets ignoring execution time are 0.3, 0.9, 1.8 s. Fixed mode waits 0.3 s
  each time. Unconfirmed operations stop further repetitions.
- Secondary reconnect incremental backoff is **multiplicative and capped**, not
  an additive delay. The existing algorithm is unchanged.
- `PL.RECONNECT_LOSS_COUNT` counts qualifying adjustment opportunities after
  threshold/cooldown gates, not individual lost packets or confirmed physical
  latency changes. Reconnect-on-loss and maximum-latency policy remain separate.
- `APP.LOUDNESS` selects configured class volume ahead of per-MAC remembered
  volume on existing effective-volume paths. It is not a universal maximum-volume
  command. `GATT.PER_DEVICE_VOLUME=false` bypasses per-MAC selection on those
  paths; it does not erase remembered volumes or change explicit manual writes.
- The GTK volume entry initializes from resolved automatic `GATT.VOLUME_VALUE`.
  It remains editable. Manual enable/UUID/timing/repetitions stay independent.
  Neither prefill nor backend-confirmed write proves physical volume/readback.
- `AUDIO.RESET_LATENCY_ON_RECONNECT` retains its broader existing trigger:
  **every DeviceConnected event**, including initial/additional connections.
  It resets to the configured `AUDIO.LAT1`/`LAT2` captured at startup, not to a
  value applied later from GTK.

### Persistence channels are separate

| Setting/channel | Meaning |
|---|---|
| Session overlay | Memory only; assigning a value does not generally apply/save it |
| `AUDIO.SAVE_ON_APPLY` | Requests config saves after changed combiner latency, including automatic changes; unchanged application does not save again |
| `APP.SAVE_CONFIG_COOLDOWN` | Minimum interval between successful recurring automatic JSON saves, session-local; zero disables throttling. Suppressed changes are not queued to a new timer; a later eligible save writes the then-current state; see the final-shutdown limitation below |
| Explicit Apply/Reset | One consumer call applies the pair; when SAVE_ON_APPLY permits, its save bypasses cooldown. This is not an atomic transaction spanning audio, session state and JSON; a persistence failure can follow successful audio application |
| `PERSIST.LATENCIES_ENABLED` | Gates latency save/restoration; also applies to explicit/final saves |
| Final shutdown JSON save | Existing shutdown save remains unthrottled and independent of SAVE_ON_APPLY; it is not guaranteed to capture a quiescent final state |
| `PERSIST.CONFIG_LOCK` | Enables the config-save `.lock`/flock protocol (default true); false skips lock-file opening/flock, not atomic replace/fsync |
| Lock-state/volume storage | Separate held-lock state path, persistence gates, and exit removal policy; not throttled by config-save cooldown |
| `ASHA.PERSIST_ON_EXIT` | Owned ASHA process survival on application exit, not JSON or session persistence; registered default remains false |

Cooldown uses the caller's source classification: `DeviceConnected` latency resets
are automatic events but call the combiner with `source="manual"`, so they flush
immediately just like explicit Apply/Reset. Packet-loss adjustments use `source="auto"`.

**Known shutdown limitation (F3, not remediated):** the current shutdown save
snapshots latency before producers stop. Merely moving it after service stops
cannot guarantee quiescence: reader joins can time out and worker executors use
non-waiting shutdown. A late update can still race the snapshot/write. Fixing this
requires an explicit producer/write-barrier design; no such synchronization or
replacement shutdown budget was introduced in this focused pass.

### Operation-specific budgets, not a global timeout

| Path | Relationship |
|---|---|
| Async bluetoothctl connect | Per-call attempt/retry share; outer attempt budget; future wait adds async buffer |
| Sync bluetoothctl connect | Attempt budget per retry iteration |
| Secondary async reconnect | Total/retry share; outer total budget; future wait adds reconnect buffer |
| Native D-Bus Connect | Wire timeout plus proxy margin, at least the caller budget |
| Ordinary D-Bus async call | Call-budget fraction and wire cap unless operation overrides |
| Manual Pair | Dedicated proxy/wire budgets and separate initial delay |
| Interactive GATT | Connect/select/write/echo phase budgets |
| One-shot GATT | Separate subprocess communicate budget |
| GATT batch | Batch timeout plus per-write budgets; cancellation is not remote rollback |
| ASHA shutdown | Separate graceful/signal/terminate/kill/reap waits |
| Exit watchdog | Separately armed watchdog; not a global deadline over earlier cleanup |

Device capacities are also independent: the global cap still applies when the
secondary cap is zero; single-device mode substitutes its own secondary cap.
Avoid enabling both mode flags. Bootstrap initially seeds primary-only, but its
later setters apply secondary-only last, so the effective mode is secondary-only
when both are true. This existing ordering is preserved. Audio
startup still checks configured primary and secondary minimum counts.

### Diagnostics without removing internal capabilities

Malformed root/section shapes, string/list/object shapes, command argument types,
invalid regex syntax, unsupported wrapper use, and demonstrated invalid domains
fail validation before startup consumers. Supported `random:`/`static:` timing
values validate all endpoints/choices rather than one random sample. Flexible
numeric coercion remains (including the established integer truncation).
Unknown file keys produce non-fatal warnings identifying the key/value/type.
Advanced command arrays and dictionary tuning remain available. Trace-token lists
`ENV.TRUTHY_VALUES` and `ENV.FALSY_VALUES` accept scalar JSON tokens, including
integers, strings and mixtures (also booleans, numbers and null), normalized by the
consumer with `str(token).strip().lower()`. Nested lists/objects are rejected;
command argument lists still require strings.

The narrowly checked consumer domains include: nonempty `REGEX.NEW_PATTERN` must
have at least three capture groups (scanner reads groups 1 and 3); empty text keeps
the existing registered-pattern fallback. `ASHA.READ_BUF_SIZE` and the integer
`GTK.LATENCY_STEP` must be at least 1. Read-buffer counts also cannot exceed the
platform `sys.maxsize` (`os.read` takes a `Py_ssize_t`); representability does not
guarantee that memory is available for an enormous allocation. Integer read counts
are resolved exactly rather than rounded through float at this boundary. These
checks do not claim to validate every possible semantic error in every internal setting.

### Language: `APP.LANGUAGE` (I18N.LANGUAGE)

`APP.LANGUAGE` selects the translation catalog the GUI and the log
funnel resolve through (empty string = English, the default). Only the
primary language subtag is honored (`de`, `de-DE`, `de_DE.UTF-8` all
select the `de` catalog); when unset, the desktop locale environment
(`LANGUAGE`, `LC_MESSAGES`, `LC_ALL`, `LANG`) decides, and
`ASHA_LANGUAGE` overrides everything for testing. Missing entries
fall back to English. See `po/README.md` for the catalog workflow.

### Retained options with unresolved consumer semantics

These keys are **not removed**, but should not be relied on as operational controls
until their intended scope is established. Similar names are not treated as aliases
without evidence. Default values remain unchanged.

| Key | Why no rewiring was invented |
|---|---|
| `APP.SHUTDOWN_JOIN_TIMEOUT` | Application shutdown delegates service stops; there is no application-owned join to receive this stored value |
| `APP.DEFAULT_RETRY_INTERVAL` | Retry/backoff paths have distinct operational controls; no established fallback consumer |
| `APP.MAX_TIMEOUT` | User-deferred; no new initial-connection or application-wide deadline |
| `APP.JOIN_TIMEOUT` | Existing joins are service-specific; no established general join |
| `PROCESS.REAP_MAX_ITER` | No corresponding iteration-based reap loop established |
| `PROCESS.REAP_SLEEP` | No corresponding reap sleep consumer established |

## The main-audio routing and the volume policy

- **`AUDIO.COMBINER_TAKE_DEFAULT`** (default **true**): when the
  combiner finishes a start ("all sorted"), the session's DEFAULT SINK
  moves to the combined sink — every application playing to the
  default now flows through the combiner's branches to the hearing
  devices. The PRIOR default is remembered first and RESTORED when the
  topology stops (including the process exit), so the session never
  points at an unloaded sink. A server restart invalidates the
  remembered prior; the next start re-observes it. Set it to `false`
  to keep the session's own default sink untouched.
- **The volume policy**: the loopback TARGET — the user's output
  device (e.g. `bluez_output.…`) — is NEVER volume-written by this
  application. Its level belongs to the desktop. The loopback's SOURCE
  (the combiner's own null sink) is created at **0%** (silent while
  the topology is still sorting) and opens to **100%** exactly when
  its side is routed — the last side's attach is the "all sorted"
  moment. The GUI's output-volume control applies to the application's
  OWN combined sink (or the in-process branch gain on the native
  backend), never to a physical device.

## The combiner's Enabled toggle

The GUI's **Enabled** toggle is the combiner's RUNTIME on/off — it
works whatever `AUDIO.COMBINER_ENABLED` said at startup (the
configuration only seeds the initial state; a disabled-by-default
combiner is exactly the one a user turns on here):

- **Off** holds the forwarding gates immediately (the acknowledged
  HOLD — no audio leaves, the ASHA session is untouched), then stops
  the combining topology through the established stop lifecycle on a
  worker thread (the loopback/null/combine modules are unloaded).
  The latency settings, the Apply/Reset row, the automatic-latency
  toggle and the status lines HIDE — the combiner needs those latency
  settings, so without it they are meaningless. The channel packs,
  the sharing controls and the devices row stay reachable: the
  section never disappears, so the user can turn the combiner back
  on without a restart.
- **On** runs the established start lifecycle on a worker (targets
  refresh, the configured sharing count, the branches, the channel
  seeding) and only then releases the forwarding gates — the release
  follows the readiness and generation checks, never precedes them,
  and never runs on the GTK thread.
- A runtime-disabled combiner is not resurrected by a reconnect or an
  audio-server restart (the auto-start paths respect the runtime
  state); the startup configuration alone auto-starts it.

### The per-side output-device dropdowns

Each side's row in the combiner section carries a **dropdown over the
live sink list** (the routing snapshot's names and descriptions). A
pick retargets that side's loopback at the chosen output device LIVE
(one monitor reconcile re-points it — no restart, no teardown). The
**Save output devices** button writes the current picks to the
configuration file (`AUDIO.ROUTING.TARGET1` / `AUDIO.TARGET2` as
exact-name selectors) — unconditionally, whatever the persistence
settings say; the result line next to the button reports the save.

The old "Share audio across devices" toggle and the "Devices" count
spinner are REMOVED (they reported the startup configuration, so the
GUI kept overriding whatever the user set). The sharing topology
itself is unchanged: `AUDIO.SHARING_ENABLED` and
`AUDIO.SHARING_COUNT` (plus the active-vs-configured counts in the
section's status line) still govern it.

## The sharing count: configured vs active

`AUDIO.SHARING_COUNT` (default 2, validated 1..=2 — larger requests
are rejected explicitly, never silently truncated) is the number of
shared output branches the routing topology materializes. It is a
**configured** intent, not a live switch:

- Changing it (the GUI spinner or a config edit) is recorded
  immediately. The **active** count — the branches the routing
  backend actually established — stays on the old topology.
- The new topology materializes at the **next combiner start**
  through the established recovery lifecycle (a device reconnect, an
  audio-server restart, an application restart). A spinner change
  never tears down branches mid-stream and never interrupts ASHA
  streaming.
- The GUI's combiner section shows both values
  (`Active sharing count` / `Configured sharing count`), a
  `Restart/recovery required to apply` marker while they differ, and
  the activation error when a start fails (the previous topology
  stands; the counts stay truthful — a topology is never reported
  active before the backend confirms it).
- A count of 1 arms the single-output topology: side 1's branch only
  (no side-2 null sink or loopback; the combined sink's slave list is
  side 1 alone). A count of 2 is the dual topology.

## Channel selection persistence

`AUDIO.CHAN1` / `AUDIO.CHAN2` (canonical `AUDIO.ROUTING.CHAN1` /
`AUDIO.ROUTING.CHAN2`; values `both`, `left`, `right`) select each
side's channel. A GUI change applies **live** through the routing
backend (the branch applies it at its next buffer — no restart, no
ASHA interruption) and, once the backend accepts it, is **persisted**
to the configuration file in one atomic write (both keys together —
a torn pair can never appear):

- The write goes to a temporary file in the same directory, is
  fsynced, inherits the original's permissions, and is renamed over
  the original; the directory is fsynced afterwards. Unrelated keys
  and sections are preserved. The legacy flat spellings and the
  historical hierarchical channel location are removed in the same
  write so neither can shadow the canonical values.
- If the backend refuses the change, nothing changes and nothing is
  saved; the GUI restores the live selection.
- If the backend accepted the change but the save fails, the runtime
  change stands, the GUI reports the failure, and **Apply** retries
  the save alone (never reapplying the channel mode).
- On startup the configured selections seed the freshly started
  routing branches (the same live pathway).

## Source precedence

**ENV > CLI > JSON config file > DEFAULTS** for initial configuration.
Setting `ENV.CLI_OVER_ENV` to `true` swaps only the first two tiers:
**CLI > ENV > JSON config file > DEFAULTS**. The JSON and DEFAULTS tiers, aliases,
coercion and validation are unchanged; the option itself and `ENV.PREFIX` are
always resolved ENV > CLI > JSON, before the swap applies.

The parser and resolver share the catalog and legacy aliases in
the Rust settings registry (`asha-rust/crates/asha-config/`), a package whose `__init__.py` re-exports the domain modules. `defaults.py` is the single registered
source of default values. Existing component settings dataclasses remain;
new manual-GATT, D-Bus operation/diagnostic, startup and manual-pair settings
are typed objects resolved from that same source. Missing CLI arguments are
`None`, not false/zero values that could mask config-file settings.

Live GTK Apply/Reset and intentional session changes remain **runtime edits**
in `SessionConfig`; they override initial values for the current session.
This is not another startup configuration source. Removing this overlay would
prevent the GUI from adjusting a value supplied at startup.

## Naming and examples

Config key `GTK.GATT.FREQUENCY_INT` maps to:
- ENV: `ASHA_GTK_GATT_FREQUENCY_INT=2`
- CLI: `--gtk-gatt-frequency-int 2`
- JSON: `{"GTK":{"GATT":{"FREQUENCY_INT":2}}}`

### Canonical hierarchical names

Every setting also has a canonical hierarchical name, and the two spellings address the same
setting in the JSON file, on the command line, in the environment and in the session overlay.
`GTK.GATT.FREQUENCY_INT` is also:
- ENV: `ASHA_UI_GATT_FREQUENCY_INT=2`
- CLI: `--ui-gatt-frequency-int 2`
- JSON: `{"UI":{"GATT":{"FREQUENCY_INT":2}}}`

Within one source the canonical name wins over the registered name (a warning names both when the
values differ); across sources the order above is unchanged. GTK Apply and every automatic save write
the canonical path (`{"AUDIO":{"LATENCY":{"LAT1":80,"LAT2":0}}}`) and remove the older spelling of the same
setting in the same write. Restart behavior is pinned per setting and does not depend on the new
prefix. The full tree, the compatibility aliases and the conflict rules are in the generated
[Config-Hierarchy](config/HIERARCHY.md) page; every wiki entry and the catalog table below show
the canonical name next to the registered one.

```bash
# Environment wins over conflicting CLI/file values.
export ASHA_GTK_ENABLED=true
export ASHA_AUDIO_ENABLED=true
export ASHA_AUDIO_LAT1=34
export ASHA_AUDIO_LAT2=0
export ASHA_GATT_VOLUME_VALUE=0xE0
python -m asha_manager --config config.json --gatt-volume-value 0xD0
# GATT entry: 0xE0, not 0xD0.
```

```bash
# CLI-only equivalent; unset conflicting ENV overrides first.
python -m asha_manager --gtk-enabled --audio-enabled \
  --audio-lat1 34 --audio-lat2 0 --gatt-volume-value 0xE0 \
  --gtk-gatt-frequency-int 1 --gtk-gatt-trigger-duration 0
```

Booleans have `--section-key` and `--no-section-key` forms. Historical aliases
such as `--gtk-ui`, `--audio-combiner`, `--lat1`, `--lat2`, `--primary-device`
remain available. Repeated scalar aliases share a destination: the last CLI
value wins *within the CLI tier*. Repeatable device flags still append.

List values accept JSON arrays or comma-separated strings. Use JSON to preserve
commas/spaces inside an element. Dictionary values use JSON objects. Shell-quote
structured arguments and use `--option=value` if the value starts with a dash.

```bash
--asha-extra-args='["--example", "value,with,commas"]'
--snap-thread-role-map='{"MainThread":"main"}'
```

`--config`/`-c` and `--app-config-path` are aliases. `ASHA_APP_CONFIG_PATH` wins
over either CLI spelling. If no explicit path is supplied, an existing file at
`APP.CONFIG_PATH`'s default location is loaded; a missing default file is
created atomically as the minimal canonical config (never overwriting an
existing/malformed file). An explicit missing or unreadable file is an error.
`~` is expanded.

Historical nested GATT file keys (`GATT.Volume.Value`, `GATT.Trigger.Duration_s`,
etc.) remain supported. Their nested spelling wins over the flat spelling
within the file tier only. ENV and CLI override either spelling. GTK and the
automatic trigger now resolve those file aliases consistently.

## Configurability scope and implementation status

Meaningful controls live in cached typed profiles; only genuinely
structural/internal contracts (protocol and ABI values, sentinels, parser capture
contracts, validation bounds) remain fixed. Every remaining fixed literal has a
per-literal justification in the retired Python literal-audit CSV (removed together with the Python package)
and the generated `literal_audit_*.csv` files, enforced by
`literal_audit.py --check`. The settings that carry a special (non-plain)
status instead of a live wired effect are listed with that status in
`asha-rust/crates/asha-config/src/registry.json`; per-setting evidence is
in `tools/configurability_matrix.csv`.

For the implemented advertisement profile, GetAll's `s -> a{sv}` and Release's
empty signatures are the supported D-Bus ABI, not tunable payload formats.
Custom interface names require a compatible peer. The no-repeat rule for an
uncertain remote mutation remains a safety constraint, not permission to retry
because a local timeout expired.

`APP.ENABLE_BLUETOOTH` and `APP.MANUAL_PAIRING` are the settings behind the
`--enable-bluetooth` and `--manual-pairing` switches (which remain as aliases of
`--app-enable-bluetooth` / `--app-manual-pairing`). Both default to false, so
nothing enables Bluetooth, starts the bluetooth service or changes pairing unless
you set one of them to true yourself, in the JSON file, the environment or on the
command line; `--no-app-enable-bluetooth` / `--no-app-manual-pairing` or an ENV
value of false turns a file value off for one run.
`--manual-pairing` is wired into the shared bounded manual-pairing workflow used
by both connection dispatch and first-run GUI confirmation: one Pair/Connect
submission per address per session, actual-connected confirmation, fail-closed
unknown handling. Manual-pair delay/budgets are configurable; the default delay
is 3.54 seconds.

Some catalog entries are compatibility metadata or conditional settings:
- `DBUS.AGENT_PROCEED_ON_FAILURE=True` is rejected before transport creation;
  False remains the default and requested Agent1 registration must succeed.
- `GTK.GATT.READ_TIMEOUT` configures the retained read API, not a GUI device read.
- `GTK.GATT.VOLUME_VALUE` is the controller's empty-request fallback; the GUI
  initializes from automatic `GATT.VOLUME_VALUE`.
- `ENV.PREFIX` selects the canonical environment namespace at loader construction.
  Its bootstrap anchor is always `ASHA_ENV_PREFIX`: anchor ENV > `--env-prefix` >
  JSON `ENV.PREFIX` > direct-construction fallback > registered `ASHA_` default.
  For example, `ASHA_ENV_PREFIX=AID_` makes `AID_GTK_WINDOW_WIDTH` the canonical
  width override; `ASHA_GTK_WINDOW_WIDTH` is no longer a fallback. Empty prefix
  is supported. NUL, `=`, non-string values and random/static wrappers are rejected.
  The prefix is cached; changing it requires a new loader/application session.
  Explicit names such as `ENV.DELAY_SECONDS_KEY`, `ENV.DBUS_TRACE_KEY` and lock
  handoff names remain absolute, including their registered default values.
  CLI help and catalog ENV columns show names for the **default** namespace.
  A prefix stored only inside JSON cannot help locate that same JSON file:
  use the fixed bootstrap anchor or CLI to select a custom configuration-path
  namespace before the file is read.
- `_ASHA_LOCK_FD`/`_ASHA_LOCK_PATH` are internal restart handoff state, not ordinary CLI settings.
- The legacy direct-construction connector API retains its disabled-cooldown
  fallback. Production bootstrap injects `APP.CONNECT_FAILURE_COOLDOWN` as before.
- `ASHA.AUTO_BUILD`, `ASHA.SINK_SOURCE`, the `ASHA_BUILD.*` family and the
  `APP.CLONE_DIR`/`APP.REPO_URL` pair are accepted legacy (Python-manager
  auto-build pipeline) settings with **no consumer in this Rust manager**:
  they change nothing at runtime. The sink executable must be built ahead
  (`cargo build --release -p asha-sink-app`) and is found via the documented
  `ASHA.TARGET_DIR` → manager-directory → `PATH` order
  (see [BUILDING.md](BUILDING.md#binary-locations-and-sink-discovery)).

Existing registered defaults remain unchanged. Previously duplicated
`ProcessSettings.persist_on_exit` now agrees with the registered **false**
default (production bootstrap already used false).

## Newly registered operational settings

- `APP.AUDIO_START_MIN_PRIMARY`, `APP.AUDIO_START_MIN_SECONDARY` (both 1):
  existing consumers previously lacked registered defaults.
- `APP.TRACE_STALE_AFTER` (300 seconds).
- `BT_CACHE.FETCH_WAIT_TIMEOUT` (10 seconds), `BT_CACHE.DEVICES_COMMAND` (`devices`).
- `BT.AD_INTERFACE_WAIT_TIMEOUT` (5 seconds).
- `MANUAL_PAIR.INITIAL_DELAY` (3.54), `MANUAL_PAIR.LOCK_POLL_INTERVAL` (0.1).
- `STARTUP.COMMAND_TIMEOUT` (30), `STARTUP.PROPERTY_CALL_TIMEOUT` (2).
- D-Bus per-operation wire/proxy budgets and margins, listed below; these
  replace inline values without adding calls, retries, sleeps or worker loops.
- `DBUS.TRACE`: empty = existing DEBUG behavior; `1`/`true` = INFO traces;
  `0`/`false` = suppress traces. Now supports CLI/file as well as ENV.
- `DBUS.ADDRESS_PARSE_WINDOW` (200), `DBUS.PATH_LOG_DEVICE_LIMIT` (6).

Positive operational budgets reject zero/negative and non-finite values;
zero is preserved for settings that allow disabling a delay or spacing.
Safety bounds remain in `schema.py`. Arbitrary CLI exposure is not a promise
that every possible value is valid. The `random:` syntax remains available
where the existing consumer supports it, not for every numeric field.

## Optional portable Linux controller exit/recovery

Both actions are **OFF by default**, independent of each other and independent
of ASHA persistence and the existing disconnect-on-exit switches. Startup
precedence remains ENV > CLI > config file > registered defaults. These new
settings are resolved at application startup, not live-reconfigured by GTK.

```json
{
  "CONTROLLER": {
    "OFF_ON_EXIT": false,
    "RESTART_ENABLED": false,
    "FAILURE_THRESHOLD": 3,
    "MAX_RESTARTS": 0
  }
}
```

- `OFF_ON_EXIT=true`: at terminal application shutdown, after service teardown,
  request a Bluetooth-wide software block through the selected transport,
  confirm the **kernel rfkill soft-block state**, then independently confirm
  BlueZ adapter OFF. A successful mutation alone is not confirmation.
  This is not called by a partial restart. ASHA persistence remains a separate
  choice: leaving ASHA alive does not override an explicitly requested radio OFF.
- `RESTART_ENABLED=true`: count consecutive **completed failed primary connection
  attempts**, collectively across configured primary devices. A top-level
  connector attempt counts once after its existing internal retry/verification
  policy completes. Secondary outcomes, filtered discoveries, slot/cooldown
  rejections and cancellations do not contribute. Existing cooldowns and attempt
  timings are unchanged.
- Only when **no primary is connected** may the threshold schedule recovery.
  Primary success clears the counter and pending recovery. At recovery, the
  counter resets to zero. Recovery waits for admitted connector attempts to
  finish and defers new ones; an in-flight primary success cancels the reset.
- Local primary tracking and fresh BlueZ ObjectManager snapshots guard the
  operation, including primaries on other adapters because both transports
  block all Bluetooth radios. Missing/unreadable state or a connected device with unknown
  name prevents automatic recovery. Snapshot checks cannot atomically exclude
  a new connection made by an independent external client after the final check.
- `MAX_RESTARTS=0` means **unlimited** cycles; a positive integer caps attempted
  controller cycles per application run. The cap survives partial restarts and
  successful connections; only a new application run resets that cap counter.
- Recovery pauses/resumes this application's discovery/advertisement using the
  existing lifecycle APIs; it retains ASHA, Agent1 registration and the existing
  D-Bus connection. It observes kernel state first and refuses recovery if any
  Bluetooth entry is hard-blocked. It requests soft-block, confirms kernel
  soft-block and BlueZ OFF separately, requests unblock, and confirms kernel
  unblocked before evaluating/powering BlueZ. If still unpowered, it submits
  one explicit BlueZ `Powered=true` request. Both kernel unblocked and BlueZ ON
  must be confirmed before normal recovery completion. There is no service
  restart, bond removal, default-agent takeover, fixed hold delay or forced
  clearing of device/cooldown state.
- This is **Bluetooth-wide**, not hci0-only: other Bluetooth devices, including
  a connected secondary when no primary is connected, can be disconnected.
- Transport failure/timeout is logged as failure or uncertainty, not success.
  Automatic controller recovery is then disabled for the rest of that run:
  no repeated power mutation after an uncertain result. Inspect `rfkill` and
  adapter state manually; a failed sequence can leave Bluetooth blocked/off
  unless `CONTROLLER.UNBLOCK_ON_FAILURE` is enabled (below).
  Ordinary connection policy is not rewritten. Exit OFF is attempted at most
  once, with no fallback to service restart or `sudo`.
- `CONTROLLER.UNBLOCK_ON_FAILURE` (default off) makes one compensating unblock
  request when the sequence fails or cannot be confirmed after it already
  requested the Bluetooth-wide block and before it requested the unblock. It
  uses a fresh rfkill handle and kernel snapshot, writes nothing unless a radio
  is still soft-blocked, never goes through a hard block, and is never repeated;
  its own failure is logged and never replaces the recovery error. A failure
  after the unblock was requested, or of the BlueZ power-on, is not compensated
  and the power-on is not retried. Recovery stays disabled for the rest of the
  run either way, and a shutdown cancel keeps the policy in the next bullet.
- A shutdown during a confirmed/submitted block cancels recovery. If exit OFF
  is disabled, recovery makes one compensating unblock request (not a power-on
  loop), provided kernel state remains observable and not hard-blocked. No
  unblocking is attempted through a newly observed hard block. If exit OFF is
  enabled, terminal shutdown keeps/requests the block.
- `CONTROLLER.UNBLOCK_ON_LATE_CANCEL` (default off) chooses how that cancellation
  policy treats a shutdown that lands after the block and the adapter off state
  are confirmed but before the unblock is requested (the final kernel observation
  and cancel check). Off keeps the earlier behavior: a cancel in that last window
  leaves the block in place. On gives that window the same single compensating
  unblock, with the same rules: skipped when exit OFF is enabled, never through a
  hard block, never repeated.
- Requires Linux `/dev/rfkill` access and the existing `gdbus`/JSON-capable
  `busctl` tools for BlueZ operations. **GNOME and NetworkManager are not
  required.** Neither feature probes services, opens rfkill, or runs commands
  when both flags are disabled.

### Radio transport selection and kernel verification

Selection occurs once at bootstrap when either controller feature is enabled,
**before mutation**. A bounded session-bus `NameHasOwner` probe and a readable,
Boolean `BluetoothAirplaneMode` property establish that the GNOME rfkill
interface is genuinely available. The probes disable D-Bus auto-start.
`XDG_CURRENT_DESKTOP` and other desktop names are not treated as proof.

- If the service/interface is available, `GnomeControllerTransport` uses
  `org.gnome.SettingsDaemon.Rfkill` as an **optional integration** for mutations.
- Otherwise, `KernelRfkillTransport` directly reads/writes `/dev/rfkill`.
  This is the normal path on KDE Plasma, XFCE, Sway, Hyprland, other desktops,
  headless systems, and unknown environments without that service. A GNOME
  session with the service missing also uses the kernel path. Availability,
  not the desktop's label, decides selection.
- There is no mid-operation fallback, no dual GNOME/kernel mutation, no
  NetworkManager call, and no `rfkill` subprocess or sysfs write in the new
  controller transport. An uncertain GNOME operation is not repeated through
  the kernel transport. Selection remains fixed for this application run.

The kernel implementation uses the packed eight-byte v1 `rfkill_event` ABI:
index, radio type, operation, soft block, hard block. Mutations use
`RFKILL_TYPE_BLUETOOTH` with `RFKILL_OP_CHANGE_ALL`, never all-radio or Wi-Fi
operations. Bluetooth-wide changes also affect the kernel default for newly
hotplugged Bluetooth radios. Add/change/remove events update each operation's
fresh snapshot; indexes are transient handles, not persistent identities.

**For both transports, `/dev/rfkill` is the authoritative radio observation.**
Logs distinguish each Bluetooth entry as `UNBLOCKED`, `SOFT_BLOCKED`,
`HARD_BLOCKED`, or `SOFT_AND_HARD_BLOCKED`. Unreadable, missing, malformed,
permission-denied, or empty Bluetooth state is `UNKNOWN / UNAVAILABLE`, never
assumed to mean unblocked or successfully off. Confirmation is bounded and
cancellation-aware. Successful kernel writes and GNOME property writes are
submissions, not proof of the resulting state.

A **hard block cannot be overridden by software**. Recovery stops with an
explicit hard-block diagnostic, without repeatedly unblocking or powering
BlueZ on. The existing fault-latch policy prevents further automatic recovery
for that run. An explicit exit soft-block can still be requested when already
hard-blocked, but success requires observing the soft block too; the two are
not collapsed into generic OFF.

Kernel rfkill and BlueZ `Adapter1.Powered`/`PowerState` are independent layers.
Kernel unblocked does not mean BlueZ powered on, and BlueZ powered on does not
prove the kernel radio is unblocked. Confirmation logs name the layer. Other
clients can still change state after any snapshot; this is not an atomic lock
against external Bluetooth/rfkill clients.

GNOME mode needs read access to `/dev/rfkill`; direct kernel mode needs
read/write access. Access depends on the system's device permissions/security
policy. Permission failure is explicitly reported: controller recovery never
prompts for sudo, escalates privileges, or requires running the entire app as
root. No udev/permission policy is installed by this application.

The separate existing explicit-startup sysfs observation/`rfkill unblock
bluetooth` path is unchanged; it is not a second controller-recovery path.

### Interaction with existing recovery and examples
- Existing `APP.RESET_ON_FAILURE` is a separate partial/application recovery
  policy, default OFF. Enabling both policies does not disable either; leave it
  OFF when testing controller-only recovery.

Examples (unset conflicting environment variables when testing CLI precedence):

```bash
# Enable only exit OFF:
python -m asha_manager --controller-off-on-exit

# Enable controller recovery: three failed primary attempts, unlimited cycles:
python -m asha_manager --controller-restart-enabled \
  --controller-failure-threshold 3 --controller-max-restarts 0

# ENV equivalents, including an optional finite cap:
export ASHA_CONTROLLER_OFF_ON_EXIT=true
export ASHA_CONTROLLER_RESTART_ENABLED=true
export ASHA_CONTROLLER_FAILURE_THRESHOLD=3
export ASHA_CONTROLLER_MAX_RESTARTS=2
```

Use `--no-controller-off-on-exit` and `--no-controller-restart-enabled` for CLI
false values. ENV still wins over those CLI flags. Operational budgets and tool
command prefixes are also registered below; positive budgets reject zero,
negative/non-finite values and unsupported random syntax.

## Cached advertisement export profile

`AdvertisementSettings` captures the export interfaces, path prefix, payload,
backend-wait and cleanup budgets. `DBUS.AD_IFACE` governs both Release and the
property dictionary namespace; `DBUS.PROPERTIES_IFACE` governs GetAll. Export
classes are created after validation with unique per-interface-pair names and
fresh decorated methods, so multiple profiles cannot overwrite each other's
metadata. The local class cache holds only weak references.

`BT.AD_LEGACY_ADVERTISING` (default **true**, CLI `--bt-ad-legacy-advertising` /
`--no-bt-ad-legacy-advertising`, default ENV `ASHA_BT_AD_LEGACY_ADVERTISING`)
controls the actual exported LegacyAdvertising boolean. This preserves the old
value; it does not guarantee a particular daemon supports or honors that extension.

The profile validates D-Bus names/paths, distinct advertisement and Properties
interfaces, peripheral/broadcast type, Bluetooth UUID syntax, string/collection
shape, and finite timing domains before export. `BT.AD_INCLUDES=[]` requests no
includes. The `local-name` include conflicts with the always-exported LocalName
property and is rejected. Other adapter-specific include capabilities are still
determined by the daemon, not guessed from configuration.

Normal registration/unregistration stays on the existing backend proxy. Direct
construction cleanup reuses the export's bus and captured service/path/interface
and `DBUS.ADVERTISEMENT_TIMEOUT`; it no longer opens another SystemBus connection
or rereads configuration. Registration/unregistration failure is not retried;
local export cleanup remains best effort. Explicit direct-call adapter overrides
are validated before their use. Legacy caller-owned thread joining uses the
captured `BT.AD_THREAD_JOIN_TIMEOUT` when no explicit budget is supplied.

Changes require reconstruction/session restart. In-flight work keeps its captured
profile. `BT.ADAPTER_PATH`, `BT.AD_MANAGER_IFACE`, and
`BT.AD_PATH_BASE` are explicitly user-approved compatibility names for their DBUS
counterparts. Across each pair, **ENV > CLI > JSON > defaults**, with the **DBUS
spelling winning ties within a tier** regardless of CLI flag order; a BT environment
value therefore beats a DBUS JSON value.

## Cached persistent-child transport profile

`PersistentProcess` now captures frozen `PersistentProcessSettings` and a validated
`PersistentTextSettings` before `Popen`. All 15 `PP.*` settings use the existing
resolver; the five random/static timing wrappers are validated across their entire
domains and sampled once per child. Subsequent I/O and cleanup do not reread sources.

New text/framing settings:

| Key | Default | Supported values / effect |
|---|---|---|
| `PP.ENCODING` | `"utf-8"` | UTF-8, ASCII or ISO-8859-1, including Python aliases such as `latin1`; used for stdin encoding and incremental stdout decoding. |
| `PP.DECODE_ERRORS` | `"replace"` | `replace`, `ignore`, `strict`; output only. Strict decode failure disables further commands and leaves the response unconfirmed. Input encoding always remains strict. |
| `PP.RESPONSE_DELIMITER` | `"\n"` | Actual LF or CRLF; complete returned-line framing and drain line counting. |
| `PP.COMMAND_TERMINATOR` | `"\n"` | Actual LF or CRLF appended once to each submitted command. |

These are **session-restart settings**, not live updates. The pool now captures an
immutable `PersistentProcessTemplate` at its construction. Existing children retain
their sampled snapshots; replacement/partial-restart children use the same captured
sources and draw fresh per-child timing samples, without resolver/ENV rereads.
Reconstruct the pool/session to apply edits. No atomic hot-refresh API is claimed.
The configured child must support the selected encoding and framing.

**Compatibility and behavior changes:**

- Existing 11 numeric/boolean defaults are unchanged. Output remains UTF-8 with
  replacement by default. Input is now explicitly UTF-8 too, rather than implicitly
  locale-dependent: this removes the previous input/output codec mismatch, but is
  an effective-default change on non-UTF-8 locales. Select a compatible encoding
  explicitly for a non-UTF-8 child; do not assume changing the client changes its peer.
- Incremental decoding preserves characters split across reads and handles EOF tails.
  LF/CRLF fragments are recognized across chunks. No command is retried after I/O failure.
- Both response readers now enforce the exact returned-line limit, retain prefetched
  remainder, and can consume complete buffered lines without new descriptor readiness.
  Before a new command, old prefetched text is discarded or exposed to the idle-output
  sink, never presented as that new command's reply.
- Explicit per-call zero timeouts/line limits no longer fall back to cached defaults.
  Negative/non-finite budgets and noninteger/negative line limits are rejected;
  invalid public send budgets fail before writing. A zero response timeout still
  permits the requested write and does **not** confirm its result.
- Drain line thresholds retain historical **between-chunk** semantics: the final
  chunk can cross `DRAIN_MAX_LINES`. Read-loop timeouts do not bound the entire
  write, pre-send drain, pacing, OS scheduling or process creation. `TERMINATE_WAIT`
  is applied separately after terminate and after a timeout-triggered kill.
- Failed writes disable future commands without falsely marking owned resources
  closed. Cleanup closes the raw input pipe before a buffered wrapper can replay
  an uncertain write; owned stdout is closed even if descriptor setup failed.
- Canonical numeric-wrapper parsing now recognizes exponent notation (for example
  `random:1e-2,2e-2`) as floating point rather than truncating its range to integer zero.
  Exact integer choices remain integers. PP byte/line integer settings avoid a
  float intermediary, including at `sys.maxsize`.

Framing strings contain real control characters. In JSON use `"\r\n"`; JSON decoding
produces CRLF. In Bash, for example, use `--pp-command-terminator=$'\r\n'`.
A literal four-character backslash-r/backslash-n string is not a supported delimiter.
No Bluetooth, native D-Bus, audio, radio or application-launch success is inferred
from the mocked transport tests.

## Cached one-shot command policy and result ownership

`CmdSettings` is now a single frozen class in the `config/settings/` package; the historical
`process/subprocess_cache.py` import re-exports that same class. Bootstrap uses
`CmdSettings.from_config(config)`. All four `CMD.*` settings and
`LOG.CMD_ERROR_PREVIEW_CHARS` are captured through canonical resolution before use.
The timeout wrapper's entire domain is validated and sampled once per policy.
Direct `CmdSettings()` construction and `cached_cmd(..., cmd_settings=None)` now
use numeric timeout snapshots instead of passing a raw `random:...` string to
`subprocess.run`. The no-settings fallback is a factory-default policy, not an
implicit live ENV/CLI resolver.

All five settings require **session reconstruction**; there is no hot-refresh
API. Source edits do not change an existing policy or an in-flight operation.
Per-call numeric TTL and timeout overrides remain supported, including zero.
Invalid overrides are rejected before execution.

Cache ownership and deliberate behavior changes:

- Each policy **instance** owns an independent result cache, even if another
  instance has identical values. Different stderr policies or sessions cannot
  reuse one another's outputs. Releasing a policy allows its cache to be reclaimed.
- `CMD.CACHE_MAX_SIZE` limits successful entries **per owner**, not global bytes,
  in-flight commands, workers or subprocess concurrency. Hits update LRU order;
  refreshing an existing entry does not evict an unrelated entry unnecessarily.
- TTL is the requesting caller's allowed result age. A fresh attempt invalidates
  the previous result for that command. Zero TTL bypasses lookup/storage and
  invalidates the old result too. Failure cannot expose an older cached success.
- Only the latest-started in-flight attempt for a command can publish a result.
  Older callers still receive their own results, but cannot overwrite newer
  cache state. This is not request coalescing: separate explicit concurrent
  requests may each execute once. No cache lock is held across execution.
- Timeouts/exceptions return `None` without automatic retry. Nonzero-exit output
  is still returned for compatibility/diagnostics, but is not cached as success.
  Cancellation propagates and clears in-flight bookkeeping.
- Arguments are copied/normalized before execution and cache-key creation. Input
  path-like arguments remain supported. Error-preview limits affect logs only,
  not returned command output.
- Fractional cache capacities/error-preview counts are rejected rather than
  silently truncated. The resolver and session overlay share that coercion;
  exact large read-count coercion also now reaches session overlays.

Existing registered defaults are unchanged. The default TTL remains zero, so
result reuse is opt-in. The direct-call timeout correction, per-owner capacity,
fresh-attempt invalidation and publication ordering are behavior changes, not
claims of identical legacy cache semantics.

Limits: result age does not establish current remote state or a write's outcome.
Environment/cwd/external-state changes are not tracked as cache dependencies.
Output byte size and number of active commands are not bounded by this entry
limit. `subprocess.run(timeout=...)` is not a total launch/OS-scheduling or process-
group cleanup deadline. Encoding, output-size, retry-safety at callers, and wider
lifecycle/algorithm policies remain part of the unfinished audit.

## Cached CLI connection-verification profile

`ConnectionVerificationSettings` captures these existing settings as one frozen
profile before owner resource creation:

| Key | Cached field | Default |
|---|---|---|
| `BTP.BLUETOOTHCTL_CMD` | `argv` (copied tuple) | `["bluetoothctl"]` |
| `BT.VERIFY_CONNECTED_CMD` | `verify_cmd` | `"info"` |
| `BT.CONNECTED_MARKER` | `connected_marker` | `"Connected: yes"` |
| `BT.CONNECTED_NOT_MARKER` | `disconnected_marker` | `"Connected: no"` |
| `BTP.DEVICE_NOT_AVAILABLE_MARKER` | `missing_marker` | `"not available"` |

**`BT.CONNECTED_NOT_MARKER` is no longer inactive.** Its established role is the
negative counterpart to the adjacent positive `bluetoothctl info` marker, not an
alias for a native boolean or the ASHA-log `PARSER.CONNECTED_FALSE_MARKER`.
The CLI backend, primary connector fallback and both sync/async secondary reconnect
verification paths now consume the same profile contract:

- Missing-device text has precedence and yields `missing`.
- Positive and negative together yield `unknown`, regardless of order.
- Negative alone yields `disconnected`; positive alone yields `connected`.
- No recognized evidence, empty output or unavailable output yields `unknown`.

Boolean consumers accept only `connected`. The connector's legacy tri-state API
maps unknown/conflicting CLI output to its existing `disconnected` nonconfirmation
route; this does not prove an observed disconnection. Its native D-Bus boolean
probe still takes priority: True/False returns immediately without a CLI fallback.
Native reconnect behavior is unchanged. No new connect/GATT operation or retry loop
was added; existing failure routing, retry limits, cancellation and target arguments
remain. Reconnect connect-outcome handling still differs from the connector's
terminal missing-device handling; this profile does not redesign it.

**Intentional baseline change:** the default negative marker now prevents a mixed
`Connected: yes` / `Connected: no` response from being accepted as positive. The
old positive-only check could accept that contradictory output. Mixed missing/
positive evidence is also not accepted. Default values themselves are unchanged.

Validation rejects empty argv/executable, non-string argv elements and NULs;
verb/markers must be nonblank valid UTF-8 without NUL, and the three marker roles
must not equal or contain one another. Whole-profile validation runs through the
existing preflight and direct constructors, before their executors/resources.
Case-sensitive substring matching is retained; there is no new locale, regex or
MAC-header grammar. Syntax checks cannot prove a custom executable/verb is read-only
or compatible: replacement peers must implement the verification contract.

All five keys require **session reconstruction**. A partial restart reuses these
owners; it is not a profile refresh. Source/argv/settings mutation cannot change
their captured verification protocol, including an in-flight reconnect. Broader
parent settings and other consumers of the shared executable remain under audit;
this is not a claim of fully immutable connector/reconnect/backend configuration.
Connection evidence is not GATT readiness or physical-write confirmation.

## Cached ASHA stream-parser profile

`AshaParserSettings` captures all 11 `PARSER.*` settings, four stream regexes
(`REGEX.RING_PATTERN`, `REMOVE_PATTERN`, `CRIT_PATTERN`, `READY_PATTERN`), and
`APP.PARSER_MAX_BUF_SIZE`. The frozen profile owns compiled patterns, encoded
framing and the retained-byte count. Bootstrap and direct parser construction use
the canonical defaults; normal feed/parsing does not reread configuration or
compile patterns. There is no live refresh: session reconstruction is required.

**New `PARSER.ENCODING`, default `"utf-8"`:** supported codecs are UTF-8, ASCII and
ISO-8859-1, including Python aliases. The delimiter uses the same encoding as the
complete output frames. Byte fragments, including split codepoints/delimiters,
remain buffered until a complete frame is available. This controls ASHA output,
not the independent `PP.ENCODING` interactive-child transport.

Validation and compatibility:

- Empty delimiters are rejected before a reader can enter a non-advancing parse
  loop. The encoded delimiter must fit within the retained overflow tail.
- Buffer capacity is a positive integer; fractional configuration values cannot
  silently truncate through either the resolver or session overlay.
- Standard decoding policies supported are `ignore`, `replace`, `strict`,
  `backslashreplace`, `surrogateescape`, and `surrogatepass`. Arbitrary registered
  handlers and encoding-only handlers are rejected. Strict decoding still raises;
  errors are not converted into successful events.
- Literal markers cannot be empty, except the historical explicit disable value
  for `CONNECTED_FALSE_MARKER`. Empty `STATE_NEW_PREFIX` remains supported for
  new-state-only output shapes. PAUSED/STREAMING tokens cannot equal/contain one
  another. Valid UTF-8/NUL-free text is required.
- Application preflight strictly rejects invalid regex syntax. The established
  **direct parser/from-settings syntax fallback** through `_safe_compile` still
  warns and uses the canonical default; its characterization tests are unchanged.
  Empty patterns continue selecting their canonical defaults.
- Ring/remove regexes require at least one capture group. Historical partial stats
  layouts remain supported: the first up-to-eight captures map in order to `occ`,
  `high`, `ring_drop`, `ring_tot`, `adapt_drop`, `adapt_tot`, `silence`, `silence_tot`.
  Extra captures remain ignored. Compilation cannot prove captured values numeric;
  malformed/optional numeric captures now warn and drop the frame instead of
  crashing or falling through into a critical event. An absent optional removal
  capture yields an empty name, preserving removal-marker handling.

**Fixed downstream contract:** custom child tokens such as `WAIT` / `PLAY` now emit
canonical internal `PAUSED` / `STREAMING` states. Previously a custom streaming token
could never pass the monitor's `STREAMING` gate. PAUSED still does not fire automatic
GATT, and repeated STREAMING stays subject to the existing one-shot/readiness gates.
The internal event names/stat field names are consumer contracts, not child text.

**Overflow remains lossy:** after appending a chunk, overflow keeps the trailing
`ceil(limit/2)` bytes, including the historical odd-limit rounding. It is not a
peak-allocation limit and may drop data or part of a character. The selected decode
policy applies. Pending two-line state is now cleared on overflow so state evidence
cannot span discarded data. The broader overflow algorithm, two-line grammar,
reader lifecycle/reset, regex complexity and monitor-policy audit are unfinished.
Existing default values are unchanged; UTF-8 was the old fixed decoder. State
normalization, invalid-profile rejection and malformed/overflow handling above are
intentional behavior corrections, not a claim of identical behavior on bad input.

## Cached ASHA cleanup timing

`AshaCleanupTimingSettings` captures six existing settings before process-manager
resources are created. The monitor shares that immutable profile, rather than
recapturing mutable source timing between owner constructions. Minimal process
adapters retain their two-budget numeric conversion/default compatibility; they
need not implement the manager's other timing fields.

| Setting | Actual consumers / meaning |
|---|---|
| `ASHA.KILL_SETTLE_DELAY` | Additional startup gap after old-process disappearance is observed; zero disables. No gap on ordinary/no-old-process startup or terminal shutdown. Newly active default 1 second; not readiness proof. |
| `ASHA.KILL_EXISTING_DEADLINE` | Existing-sink polling after the cleanup signal and before launch. Zero skips waiting, not existence checks. Each sleep is clipped to remaining time. |
| `ASHA.KILL_POLL_INTERVAL` | Spacing of existing-sink, terminate-existence and owned-descendant checks. Deadline-based sleeps are clipped; count-based termination retains its configured count. |
| `ASHA.KILL_RETRY_COUNT` | Maximum terminate-existence checks before forced escalation. Zero goes directly from the initial signal to escalation; not repeated Bluetooth requests. |
| `ASHA.TERMINATE_WAIT_TIMEOUT` | Duplicate terminate caller's event wait; timeout returns without competing cleanup. Also the monitor's terminate-stage exit wait. |
| `ASHA.POST_SIGKILL_WAIT_TIMEOUT` | Manager's final child wait, whether already gone or escalation attempted. Also the monitor's final escalation exit wait and separate reap budget. |

Budgets must be finite, nonnegative and no larger than `threading.TIMEOUT_MAX`;
poll spacing must be positive. Retry count must be an exact nonnegative
platform-sized integer (fractional inputs are not silently floored). Zero-duration
waits are nonblocking, not success proof. Failed configuration coercion cannot
silently select the default in bootstrap. Registered defaults still win when absent.

All six require **session reconstruction**: partial restart reuses the process
manager, and there is no hot-refresh API. Source edits cannot alter an in-flight
cleanup. Existing defaults are unchanged. Clipping the last existing-sink sleep
corrects prior deadline overshoot; enumeration/signalling themselves are not
bounded by this polling deadline. These are per-phase budgets, not a global shutdown
cap. Multiple monitor waits can each consume the configured per-phase allowance.

This does not complete lifecycle work: signal selection and other ProcessSettings
fields still need snapshots/validation; cleanup ownership after unconfirmed exits,
thread ownership and the remaining unused grace/reap settings remain pending.
`ASHA.TERMINATE_GRACE`, `TERMINATE_POLL` and `PROCESS.*` reap/scan
settings were not given invented aliases or used to override these named budgets.

## Connection-health monitor policy

`ConnectionMonitorSettings` is now frozen and captured by the monitor, including
copies of mutable legacy input objects. All five `MONITOR.*` settings require
session reconstruction: BluetoothManager retains the monitor, and starting/stopping
it does not replace its policy. No live refresh or operational resolver reads.

- `ACTIVE_SLEEP` / `IDLE_SLEEP`: positive finite interruptible waits between passes,
  selected by registered primary/secondary counts. These are not discovery controls.
- `CHECK_TTL`: nonnegative reuse interval for an address with a prior confirmed
  status. Zero disables reuse. Previously an absent timestamp was treated as zero;
  a large TTL relative to system uptime could suppress the first-ever check. An
  unverified address is now checked immediately; a real timestamp of zero is valid.
- `JOIN_TIMEOUT`: nonnegative bounded join allowance, not proof that a worker exited.
- **New `LOSS_CONFIRMATION_CHECKS`, default 2:** positive platform-sized integer.
  Within one pass, this many consecutive non-confirming read-only status results
  precede local device removal and `DeviceDisconnected` publication. Any confirmed
  status stops the sequence. There is no added delay between reads. Increasing it
  increases status-query cost; it does not retry Pair, Connect or GATT writes.

Timing values must not exceed `threading.TIMEOUT_MAX`. Fractional confirmation
counts, nonfinite values, negative waits and zero polling sleeps are rejected before
resources are created. Global preflight, direct constructors and session-overlay
validation use the existing canonical configuration architecture.

**Limits of the evidence:** backend `False` can mean unknown/non-confirmation, not
proven remote disconnection. The new policy preserves the existing default two-read
behavior and its local removal consequences; it does not upgrade status evidence.
Read exceptions abort the pass without removal. Cancellation is checked before and
after each read; observed cancellation abandons the pending decision. This cannot
interrupt an already-blocking backend call or make the final check/removal atomic
against a concurrent reconnect. Worker ownership/repeated-start protection is now
implemented below; generation protection remains unfinished.

Source mutation cannot change a running pass. Stale timestamp reconciliation remains
intact. Logging now reports exhausted confirmation rather than prematurely calling
a device lost after the first negative check. Old registered default values are
unchanged; first-check TTL handling and observed-cancellation handling are intentional
corrections. Local removal does not itself invoke BlueZ RemoveDevice or delete bonds;
existing event subscribers may initiate their existing recovery behavior.

## Connection-monitor producer ownership

ConnectionMonitor now serializes worker registration with a lifecycle lock. `start()`
refuses a duplicate or still-retiring live worker without clearing its cancellation
event. Accepted startup creates a fresh event and passes it explicitly to that worker.
A retiring loop cannot switch to a replacement session's event.

`stop()` signals cancellation, captures the worker and joins outside the lock with
cached `MONITOR.JOIN_TIMEOUT`. A timed-out worker remains owned and is warned about;
new startup is refused while it lives. Self-stop requests cancellation without trying
to join itself. A stopped registration is cleared by identity, so completion of an
older stop cannot erase a newer worker. Multiple finished stops are harmless. Thread
construction failure preserves existing state; start failure cancels and retains any
worker that became alive before the error. Join errors propagate with ownership kept.

`start()` returns whether startup was accepted; `stop()` reports whether its captured
worker finished, not global quiescence. A replacement can start after the old worker
has actually exited while an older join is completing. The old stop result must not
be interpreted as saying that replacement is also stopped.

Existing five MONITOR defaults, confirmation counts, TTL reuse/reconciliation, active/
idle spacing, removal/event behavior and daemon choice remain unchanged. Blocking
backend calls are not interrupted. The final status-check/removal gap is not made
atomic against reconnection; device-generation protection remains pending. This is
local worker ownership, not a global shutdown deadline. APP.USE_DAEMON_THREADS is
now wired separately as documented below. No inactive setting was assigned a speculative consumer.

## Internal health-monitor settings and worker ownership

Frozen `HealthMonitorSettings` captures `APP.HEALTH_CHECK_INTERVAL` and
`APP.HEALTH_JOIN_TIMEOUT` using canonical defaults. Mutable direct inputs are copied.
Both settings require session reconstruction; stopping/starting the service does not
refresh its policy. Failed bootstrap coercion is rejected rather than defaulted away.

- **Interval:** finite seconds in `-threading.TIMEOUT_MAX..threading.TIMEOUT_MAX`.
  Zero/negative disables the service, preserving the historical start guard. Positive
  intervals are interruptible waits before each collection pass; collection duration
  is additional. This service collects diagnostics, not Bluetooth retry/discovery work.
- **Join timeout:** finite nonnegative seconds up to `threading.TIMEOUT_MAX`. Zero
  performs a nonblocking join. The timeout is not proof that a worker has exited.

Lifecycle corrections retain worker ownership. Start refuses a second worker while
its predecessor is alive, including after a timed-out stop. Stop requests cancellation
and joins outside the lifecycle lock; a callback may self-stop without self-joining.
A timed-out join logs a warning and retains the worker reference. A successful join
clears only the worker that stop captured, not a replacement started concurrently.
Each worker captures its own cancellation event so a restarted service cannot make
an older worker observe a replacement event. Failed thread start clears its unstarted
registration and propagates the error. Stopped services can be started again with a
fresh cancellation event and the same immutable configuration.

`start()` reports whether it started a worker. `stop()` reports whether its captured
worker is stopped (True also when no worker exists); self-stop/timeout return False.
This is not a global quiescence promise if a caller concurrently starts a replacement.
A blocking health-provider callback cannot be forcibly interrupted by the join budget.
The historical daemon=True default remains; `APP.USE_DAEMON_THREADS` now selects
the direct worker daemon policy, not runtime/library-owned threads. Other
services still require ownership audits. Existing defaults are unchanged; duplicate
start, timed-out stop, restart and self-stop handling are deliberate lifecycle fixes.

## Shared asyncio join policy and retiring-worker ownership

Frozen `AsyncLoopSettings` captures `APP.ASYNC_LOOP_JOIN_TIMEOUT` before manager
resources. Bootstrap and direct construction use the canonical default, **2 seconds**.
Finite nonnegative values up to `threading.TIMEOUT_MAX` are supported; zero performs
a nonblocking join, not proof of exit. Invalid bootstrap coercion is not hidden by a
fallback. The setting requires session reconstruction: restarting a loop inside the
same manager does not refresh its policy.

Stop still detaches public `loop`/`thread` handles and rejects submissions with the
existing `AsyncLoopUnavailable` contract. It now retains a private retiring-loop/
worker pair after a join timeout. Start refuses an overlapping worker until that
predecessor finishes; a subsequent stop can account for completion. Each worker is
passed its actual loop, so stopping before its target begins cannot lose ownership
of the loop to close. Failed thread construction/start closes the unstarted loop,
clears registration and propagates the error.

The lifecycle lock serializes start and submission enqueue with the stop barrier.
Joins happen outside that lock, and self-stop does not self-join. Cleanup clears only
its captured retiring registration, not a concurrently started replacement. A confirmed
loop-close race during stop scheduling is tolerated; unexpected scheduling errors
propagate with ownership retained. Startup-window submissions remain supported and
rejected coroutine objects remain closed. `start()` reports whether it started a
worker; `stop()` reports completion of its captured worker (False for timeout/self-stop).
Neither return value promises global quiescence under a concurrent restart.

**Unfinished boundaries:** this join budget does not kill executor jobs, cancel remote
operations, bound all stop-related lock/scheduling work, or prove outstanding work
completed. Executor shutdown, pending-task draining, cancellation-resistant work and
global thread ownership still needs audit. Successfully enqueued work is not thereby
guaranteed to finish during shutdown. Existing executor shutdown/error behavior and
connector cancellation behavior were not redesigned. No new retry of uncertain writes
was introduced. The worker now uses the frozen `APP.USE_DAEMON_THREADS` policy (default True);
runtime/library executor threads remain outside its scope.

## Frozen packet-loss policy

All **16 `PL.*` settings** are captured by frozen `PacketLossSettings`. The adjuster
copies legacy mutable settings inputs, while an already-validated frozen profile is
retained. The detector, latency computation, manual-reset callback and reconnect/reset
predicates no longer mix initial values with subsequent source changes. All require
**session reconstruction**; resetting after reconnect clears runtime history, not
configuration. No hot refresh was added.

Validation applies at global preflight, actual bootstrap and direct profile capture:

- Exact integer domains preserve existing threshold 1..100, step 1..500 and latency
  ceiling 0..500. History capacity is nonnegative/platform-sized; reconnect opportunity
  count is positive/platform-sized. Fractional counts cannot silently truncate.
- `simple` permits history sizes 0 and 1. `drift_spike` requires at least 2; formerly
  accepted smaller histories could never detect loss. Such combinations now fail early.
- Minimum spike-channel count is 0..3. Zero retains its meaningful drift-only behavior:
  no spike-channel requirement, but drift and positive aggregate-delta gates remain.
  Drift/spike thresholds are finite nonnegative counter deltas; fractional values work.
- Sink targets remain `asha`, `bt`, `both`; detection modes remain `simple`, `drift_spike`.
  Boolean settings must resolve as booleans.
- Every cooldown wrapper endpoint/choice is checked against 0..300 seconds before
  sampling. The operational profile samples once; feed/reset/reconnect checks do not
  resample. Whole-profile preflight may construct its own validation profile. Defaults
  remain `random:2.0,4.0`, not a newly fixed cooldown.

Non-default consumer tests cover enable/threshold, step/ceiling/sink selection,
cooldown equality, bounded histories, both detection modes, drift equality, strict
spike comparison, all simultaneous-channel counts, reconnect count/master/maxed gates,
manual reset and reconnect reset permission. No physical latency or radio operation
is performed by these tests. Reconnect counts remain adjustment **opportunities**, not
packets or confirmed physical changes.

**Data isolation correction:** feed copies the incoming statistics dictionary before
retaining its baseline. A caller modifying an earlier dictionary can no longer rewrite
the next delta. This protects post-feed mutation, not changes made before invocation.
Existing registered defaults are unchanged; rejecting invalid/inert profiles and
isolating retained samples are deliberate changes.

**Algorithm audit is still incomplete:** the existing latest-two-sample absolute-delta
filter, positive aggregate gate, counter-reset/wrap behavior, pending-count treatment
of filtered samples, selected-sink/maxed bookkeeping, initial cooldown origin and
feed/compute sequencing remain as implemented. Histories bound retained samples; they
are not averaging windows. `ENABLED` gates feed, not independently called latency math.
This snapshot conversion does not certify all those algorithm choices or make every
remaining algorithm literal configurable. No reconnect/Pair/GATT retry policy changed.

## Connection-delay deadline policy

Frozen `ConnectionDelaySettings` captures all five `DELAY.*` keys and
`ENV.DELAY_SECONDS_KEY`. Mutable direct inputs are copied. Sources, including the
explicit environment name and legacy positive-seconds enable shorthand, resolve at
construction; operational gate calls do not reread configuration/environment. Explicit
False still defeats the shorthand. All six keys require session reconstruction;
reset/rearm does not refresh settings.

Validation rejects nonfinite/negative seconds, non-boolean switches, unsupported
roles and empty environment names or names containing NUL/`=`. Environment names
are not unnecessarily restricted to shell identifiers (e.g. a hyphen is supported).
The existing schema now declares the explicit environment-key setting used by the
seconds consumer: preflight validates the same effective source, not a shadowed
canonical ENV or JSON value. The selected explicit name remains authoritative;
absence does not silently fall back to a different canonical environment name.

The gate uses a **monotonic deadline, not a timer thread**. The old timer only cleared
an internal flag and logged completion; no completion event or external callback was
published. Callers already poll `is_active()`. An eligible start atomically checks
and arms the deadline; a duplicate start cannot extend an active gate. At/after the
deadline a gate query observes expiry. Zero duration never creates a transient active
gate. Reset clears the deadline immediately with no cancelled worker or blocking join.
`start()` reports whether the eligible arm was accepted (including zero duration).

Role filtering (`all`/`primary`/`secondary`), optional presence of both classes, and
disconnect-reset policy retain their meanings. Disconnect with a missing device
manager remains a no-op; disconnect role does not introduce a new filter. Device
presence is a precondition observation, not an atomic connection-generation proof.

**Observable change:** completion logging is lazy, on expiry observation rather than
on a background timer callback. Timer scheduling jitter and stale callback concerns
are removed, but a caller that never queries the gate receives no completion log.
Existing defaults are unchanged, including default disabled. The gate does not sleep,
perform Bluetooth actions, change target eligibility, or promise an atomic reconnect
transaction. Normal lock/logging costs still exist; no delay-duration wait or timer
join is introduced on UI/connection paths. Broader global thread policy remains pending.

## Frozen scanner profile and supported repeated command

`ScannerSettings` now captures 19 fields before pool/lock/process resources. Command
argv is copied into tuples, the scan request is encoded once, and each subprocess
argv construction returns a fresh list. Existing private `_bt_cmd` list compatibility
is retained with an independent copy. Mutable source configuration cannot change an
existing scanner. Actual bootstrap uses the profile factory and passes its resolved
backend-capability flag; configured backend preference alone is not capability proof.

Domains: exact worker count 1..64; nonnegative platform-sized processed capacity;
positive platform-sized read size; finite nonnegative wait/restart/TTL values up to
`threading.TIMEOUT_MAX`; positive select and legacy enumeration spacing. Application
`SCAN.POLL_INTERVAL` retains its existing 0.1..300 schema range; direct minimal wiring
still permits smaller positive intervals. Zero join/reap/restart delays are supported
and are not success proof. Zero processed TTL preserves no-expiry behavior; processed
overflow retains the historical **clear-all when above capacity** algorithm, not FIFO
or a hard peak-allocation bound. All profile fields are validated before resources.

`SCAN.COMMAND` (and its established `SCAN.ON_CMD` alias) supports only the repeatable
single-line commands **scan on/off/le/bredr**. NUL/CR/LF, invalid UTF-8, blank commands
and other verbs are rejected. This deliberately rejects previously accepted arbitrary
commands that could otherwise be repeated after process restart. It does not prove
what a custom configured executable does with that request. Alias precedence remains
canonical-within-tier and ENV over CLI/JSON; the actual wire bytes are tested.
`SCAN.WRAPPER_CMD=[]` disables the wrapper. Existing one-time unwrapped fallback and
owned stdin/stdout cleanup remain; their characterization tests are preserved.

All captured scanner settings require session reconstruction. So does `BT.USE_DBUS`:
bootstrap chooses the backend class once, and partial restart initializes the retained
backend instead of selecting another class. A real scanner stop/start test confirms
source command edits remain unapplied until new construction. Other consumers of
shared keys are not thereby certified fully converted.

**Legacy fallback caveat:** `SCAN.DBUS_POLL_INTERVAL` only supplies direct/minimal
wiring when `poll_interval` is None or numeric zero. Production resolves registered
`SCAN.POLL_INTERVAL`, which wins; this is not an independent native/application poll
control. An omitted direct wrapper still means no wrapper. Invalid application
coercion cannot use these direct-API fallback paths to conceal bad configuration.

**Unfinished scanner work:** dispatch/executor cancellation and broader admission
policy still need audit. Frozen discovery grammar, output framing and retained-tail
limits are documented below. Device-name collection ownership is covered by the new
frozen name-selection section; broader controller and admission policies remain pending. Producer retention,
interruptible retry and precise wrapper fallback are covered below;
per-read capacity is not a bound on an unterminated line. Pool sizing is not full queue/
in-flight capacity control, and global thread ownership is not complete.
APP.POLL_DEVICES_ENABLED governs all scanner-owned automatic discovery; the activation
section below defines that scope.

## Scanner producer ownership across stop/restart

Scanner start/stop now uses a lifecycle barrier. Start refuses duplicate producers,
a concurrent stop, a permanently stopped pool, and a previous producer still alive
following a join timeout. Refusals are logged. Existing enumeration-before-scanline
ordering and native discovery-before-enumeration ordering remain.

Stop signals cancellation, snapshots the two producer workers, and joins each outside
the lifecycle lock using captured `APP.SCAN_THREAD_JOIN_TIMEOUT`. A timed-out worker
is retained and warned about, not discarded. Self-stop requests cancellation without
self-joining. Finished registrations are cleared by identity. A later partial restart
may reuse the existing pool only after producers finish; permanent stop is terminal
for that scanner instance and requires reconstruction to start again.

Concurrent permanent-stop intent is latched even when another stop owns the joins.
Queued-future cancellation/pool shutdown happens once after successful shutdown;
an unexpected shutdown error propagates, preserves the terminal gate and permits a
later explicit cleanup attempt. Pool shutdown occurs outside the lifecycle lock.
Thread startup failure cancels the producer session, retains any predecessor already
started, and attempts native discovery rollback when applicable. Rollback failure is
logged, not reported as success. Dispatch arriving after observed cancellation is
rejected before processed-bookkeeping/pool submission.

`start()` reports whether producer startup was accepted. `stop()` reports whether
its captured producers have stopped; it does **not** prove native discovery stopped,
that running connect-pool jobs finished, or that remote operations were cancelled.
Per-worker join allowances do not bound all native calls/lock acquisition. The daemon
policy is unchanged. Restart sleeps still cannot be interrupted mid-sleep, framing
and filter-list audit remain pending, and dispatch checking is not an atomic
check-to-submit barrier against cancellation occurring just afterward. No Pair/GATT
write is repeated or remotely undone by these ownership changes. Existing settings
and defaults are unchanged; no new configuration mechanism or knob was added.

## Scanner retry cancellation, fallback and target-list isolation

The existing captured `SCAN.RESTART_DELAY` now uses the scanner stop event's wait,
not an uninterruptible sleep. Normal exit and failure paths perform owned child/pipe
cleanup **before** waiting. Stop wakes the retry wait; it does not interrupt a blocking
Popen, pipe write, read, native call or cleanup operation. Cleanup still uses its existing
per-phase budgets, not a newly invented total shutdown deadline. Zero delay remains
an immediate retry policy, not a rate limit.

The one-time unwrapped fallback now occurs only for `ENOENT` **before Popen succeeds**
while a wrapper is configured. Permission, resource and executable-format failures do
not bypass the configured wrapper. Nor do failures during write/flush, fcntl, select,
read or parsing after a child was created—even if their errno happens to be ENOENT.
Those failures clean up and back off using the same wrapper. An actual wrapper process
that starts and exits unsuccessfully is not proof that the wrapper is missing. The
existing missing-wrapper compatibility fallback still retries immediately once, and a
missing client then follows normal backoff. There is no automatic uncertain-write
retry added to Pair/GATT or any other command path.

Primary/secondary filter arguments are copied into scanner-owned tuples at construction.
Caller mutation no longer changes a running scanner's matching policy. This is not a
claim that all other consumers of those application lists have immutable snapshots.

## Activated automatic-discovery switch — user-defined scope

**`APP.POLL_DEVICES_ENABLED` is now operational.** Historical registration did not
establish its scope. The user explicitly selected **all automatic discovery**, not
merely known-device polling. The chosen implementation is limited to scanner-owned
activity and preserves manual-control independence.

- `True` (unchanged default): existing native/text discovery and automatic dispatch.
- `False`: no scanner native discovery startup, enumeration worker or scan-line
  worker; direct calls to their worker entry points also return without work.
  Automatic dispatch and device callbacks are gated before submission/invocation.
- A disabled scanner does not call native stop-discovery during its cleanup: it did
  not start that discovery and must not stop discovery belonging to manual activity.
  It does not close/disable the shared backend. Its inert executor object is still
  allocated and released on terminal stop, but no scanner jobs are submitted.
- Manual Pair/Connect/GATT policies remain separate. This is not a global switch for
  health checks, advertisements, reconnect services or automatic GATT triggered by
  separately established connections. Their existing settings remain authoritative.

The existing boolean resolves ENV > CLI > JSON > DEFAULTS, including explicit False
beating default True. It is captured in frozen `ScannerSettings.poll_devices_enabled`
and requires **session reconstruction**. A source edit does not dynamically stop an
old enabled scanner or cancel a remote operation. No new setting/default was added.
Default True preserves the old effective behavior; explicitly configured False now
has the requested effect instead of being ignored.

```json
{"APP": {"POLL_DEVICES_ENABLED": false}}
```

CLI: `--no-app-poll-devices-enabled`; default-namespace ENV:
`ASHA_APP_POLL_DEVICES_ENABLED=false`. The decision resolves one of the originally
inactive keys; **22 of those original keys remain pending**, not collectively declared
blocked. Existing scanner filter-owner and executor/admission limitations remain
described above; the new framing contract and memory boundaries follow.

## Scanner output text and bounded-record profile

Four new registered scanner policies replace the previously hardcoded output framing:

| Key | Default | Meaning |
|---|---|---|
| `SCAN.ENCODING` | `utf-8` | Output text codec: utf-8, ascii or iso8859-1; standard aliases accepted. |
| `SCAN.DECODE_ERRORS` | `ignore` | Standard handler: ignore, replace, strict, backslashreplace, surrogateescape or surrogatepass. |
| `SCAN.LINE_DELIM` | `"\n"` | Nonempty decoded record delimiter, encodable in the selected codec. |
| `SCAN.MAX_LINE_CHARS` | `0` | Maximum decoded record characters, excluding delimiter and before whitespace stripping; zero means unlimited. |

These use the existing DEFAULTS → ENV > CLI > JSON resolver, global preflight and
frozen ScannerSettings; no alternate configuration mechanism. They require session
reconstruction. CLI flags are `--scan-encoding`, `--scan-decode-errors`,
`--scan-line-delim`, `--scan-max-line-chars`; default-namespace ENV names are
`ASHA_SCAN_ENCODING`, `ASHA_SCAN_DECODE_ERRORS`, `ASHA_SCAN_LINE_DELIM`,
`ASHA_SCAN_MAX_LINE_CHARS`. Explicit zero overrides positive values at lower source tiers.

The codec is normalized and its incremental-decoder factory cached before resources.
Each child gets fresh decoder/overflow state. Multi-byte characters and delimiters can
cross read boundaries. A process restart cannot join an old child's partial character,
text tail or overflow state to a new child's output. The old positional ScannerSettings
constructor remains compatible. Native enumeration does not consume subprocess framing.

**Default-preserving except a demonstrated bug fix:** defaults retain UTF-8, ignore,
newline and unlimited records. Valid characters split across reads are now preserved,
where independently decoding each chunk previously dropped them. This can restore a
name-filter match for a non-ASCII device name. Invalid bytes still follow ignore by
default. Whitespace stripping and discard of unterminated EOF remain unchanged. Strict
malformed-byte errors propagate to the existing scanner error/cleanup/backoff path;
there is no final decode/dispatch of an incomplete EOF record. Output encoding does
not change the separately validated UTF-8 `scan on/off/le/bredr` command bytes.

For a positive limit, a complete oversized record is skipped. If an unfinished record
exceeds the limit, the scanner discards through the next complete delimiter; it never
dispatches a truncated suffix as a new record. It retains only a possible delimiter
prefix while discarding and warns once per oversized record. Pending normal text is
bounded by `MAX_LINE_CHARS + len(LINE_DELIM) - 1`, plus the supported codec's small
partial-character state. Current raw read, decoded-chunk and concatenation allocations
are separate: this is **not** a hard peak-memory bound. Zero deliberately retains the
historical unlimited-tail behavior. These settings are scanner-specific, not aliases
for the separate ASHA/PARSER stream profile.

## Frozen discovery regex profile and capture-layout validation

`DiscoveryRegexSettings` captures four existing settings and caches their compiled
patterns before manager-owned resources:

- `REGEX.NEW_PATTERN`: scanner new-device record, address group 1 and name group 3.
- `REGEX.CHG_PATTERN`: scanner name-change record, the same required capture layout.
- `REGEX.DEVICE_PATTERN`: scanner plain Device record; also captured independently by
  BluetoothCache for known-device enumeration. It is not a fixed cache parser.
- `REGEX.MAC_PATTERN`: connector address-admission regex. Existing `match`, not
  `fullmatch`, behavior remains. It does not redefine BlueZ identity or prove connectivity.

The existing resolver and global preflight reject malformed syntax; all three record
patterns require at least three capture groups. This closes CHG's missing-layout
validation, which previously allowed a syntactically valid pattern to fail when the
scanner accessed group 3. Valid regex compilation/group counts do not prove capture
meaning, address authenticity or bounded matching time. Pathological regex execution
and broader scanner/connector admission policy remain separate work.

Application empty NEW/CHG/MAC strings retain their established canonical-default
fallback. Empty DEVICE remains rejected by application preflight. The direct legacy
manager API deliberately retains its syntax compatibility behavior: nondefault malformed
NEW/CHG patterns take the characterized fatal/config-error path; malformed DEVICE/MAC
patterns warn and fall back. Direct empty/None inputs still select defaults. The old
helper remains available, with its characterization tests unchanged. The legacy fatal
heuristic is not presented as evidence that a value actually came from CLI.

Manager stores a frozen profile and supplies its compiled objects to scanner and
connector contexts. Changes to source configuration or the original manager settings
cannot alter these existing consumers. No operational recompile or live refresh is
introduced. All four settings require **session reconstruction**, not a partial backend
restart. Their defaults, existing ENV/CLI aliases and scanner match precedence remain
unchanged. This does not freeze every other field in BluetoothManagerSettings or other
shared context values; broader conversion remains pending.

## Frozen device-name selection inputs

`DeviceNameSettings` now captures existing `APP.PRIMARY_DEVICES`,
`APP.SECONDARY_DEVICES` and `BLACKLIST` as copied tuples. The manager validates/captures
before component resources, passes immutable names to its scanner and connector, and
the connector also captures inputs on direct construction. The scanner retains its
own tuples. The controller's primary-connected recovery guard already captures its
own primary tuple; a new mocked actual-consumer test verifies its source isolation.
This does not certify the controller's other configuration fields as converted.

Global preflight uses the existing resolver/schema and this typed profile. Direct
inputs must be lists/tuples of strings. No alternate configuration source or new setting
was introduced; all defaults and ENV > CLI > JSON behavior are unchanged. Empty lists
remain authoritative, including `BLACKLIST=[]` overriding the default DFU name entry.
All three keys require **session reconstruction**. Mutating original settings/context
lists no longer changes the existing connector's admission or role-selection policy.

Existing rules are deliberately preserved, rather than silently redesigned:

- Names are case-sensitive substrings, not stable Bluetooth identities or UUIDs.
- Scanner discovery eligibility matches a nonempty primary **or** secondary substring.
- Connector assigns primary when any primary substring matches, otherwise secondary.
  A name matching both stays primary. Direct connector calls retain their historical
  secondary fallback even for names that would not pass scanner discovery filtering.
- The blacklist is checked by connector admission; it does **not** disable radio
  discovery or enumeration and is not claimed as a scanner pre-submission filter.
- Empty strings, duplicates and order are not normalized. Scanner ignores empty match
  strings; connector's historical substring tests do not: an empty primary substring
  matches every name, and an empty blacklist substring rejects every name.
- Dynamic primary-only/secondary-only mode behavior remains separate and unchanged.
  No manual Pair/GATT controls or recovery mutations were added.

`APP.FILTER_DFU` has since been activated as the independent gate documented below, and
`APP.PRIORITY_PRIMARY` is active too: stable primary-first ordering within known-device
enumeration batches (`False` keeps backend order). These name inputs are not aliases for either. Snapshot isolation completes this collection ownership
slice, not all admission/queue/lifecycle algorithm work.

## Frozen secondary-reconnect scheduling policy

`ReconnectBackoffSettings` captures six existing keys before executor allocation:
`RECONN.SECONDARY_MODE`, `SECONDARY_INITIAL_DELAY`, `SECONDARY_MAX_DELAY`,
`SECONDARY_MAX_ATTEMPTS`, `SECONDARY_BACKOFF_MULTIPLIER`, and `SECONDARY_RETRY_ATTEMPTS`
(all under RECONN). The existing resolver and global preflight validate this profile;
no new setting or configuration source. Each outer worker uses the immutable captured
profile. Source edits or mutation of the original SecondaryReconnectSettings cannot
change it, even for a later worker on that same manager. Session reconstruction required.

Domains: exact nonnegative platform-sized counts; finite nonnegative wait durations
through threading.TIMEOUT_MAX; finite nonnegative multiplier through the maximum finite
float. Booleans/fractional counts and malformed values fail before resources. Direct
integer numeric inputs are normalized to floats for arithmetic, avoiding unbounded
integer exponent construction. Mode remains text, not an incompatible new enum.

Preserved scheduling semantics:

- Initial wait is INITIAL_DELAY, even if it exceeds MAX_DELAY.
- Constant repeats INITIAL_DELAY; MAX_DELAY does not cap constant waits.
- Incremental multiplies the previous delay and then caps it.
- Every other mode string—including the established exponential spelling—recomputes
  INITIAL_DELAY × multiplier**failed_cycles and caps the result. It does not become
  incremental: shrinking multipliers and an initial wait above the cap distinguish them.
- Zero outer attempts means no outer cycles, not unlimited. Zero inner retries is
  forwarded as zero, not clamped to one. Existing slot bookkeeping is unchanged.
- Zero waits and multipliers remain supported; the finite cycle count still applies.
  These settings are not a guaranteed rate limit. Cancellation during the event wait
  exits before the next attempt; successful attempts stop the outer schedule.

**Overflow correction:** the exponential branch previously could fail while computing
the power, before applying its cap. Normal arithmetic remains unchanged. On power
overflow only, the profile uses logarithmic magnitude arithmetic to compute the capped
result, including tiny initial values whose product is below the cap. That rare fallback
has normal floating-point rounding. It avoids prematurely aborting the configured
schedule; it does not invent extra attempts beyond the configured outer/inner counts.

This is the scheduling slice, not a complete freeze of SecondaryReconnectSettings.
Enable flags, reconnect-time GATT, partial-restart flags, total wire budgets, executor/
generation ownership and broader retry safety still require their audits. Transport
outcome classification, Pair/GATT write repetition and cancellation of uncertain remote
operations were not changed or newly certified by these scheduling tests.

## Activated APP.FILTER_DFU — user-selected independent DFU rule

Historical in-memory inspection of historical_workfiles.zip and the v3 manual-pairing
archive found registration/migration but no operative DFU identity rule. The user was
asked specifically and selected **any standalone case-insensitive DFU token** rather
than just the existing Example Hearing Aid DFU blacklist label. This decision activates
one of the originally inactive controls, reducing that backlog from 23 to **22**.

- `APP.FILTER_DFU=True` (existing default) rejects names matching the independent DFU
  pattern before scanner submission/processed bookkeeping, before scanner callback
  execution, during connector admission, and before secondary reconnect queue/bookkeeping.
- `APP.FILTER_DFU=False` skips only this gate. Explicit BLACKLIST exclusions still apply;
  this setting is not a blacklist enable switch or a bypass of other target/mode rules.
- New `REGEX.DFU_PATTERN` defaults to `(?i)\bDFU\b`, keeping the identity parser
  configurable rather than hardcoded. Python Unicode word boundaries apply: letters,
  digits and underscore are word characters. `target dfu` and `DFU-target` match;
  `preDFU`, `DFUish`, `_DFU`, `DFU_`, `éDFU`, and `DFU9` do not.
- Manual GATT/Pair controls remain separate. A real manual-GATT consumer with mocked
  backend still writes to a connected DFU-named device. This policy does not stop the
  radio discovering devices, remove BlueZ objects/bonds, close the backend, disconnect
  existing devices, or globally disable GATT/advertising/health checks.

Both settings resolve through the existing architecture into frozen DfuFilterSettings
with a cached compiled regex, validated before owner resources. Manager shares its
profile with scanner and connector; reconnect independently captures the same resolved
settings. Session reconstruction required; editing sources cannot change a running
owner or cancel an already-running operation. Empty/malformed regex and malformed
boolean are rejected, including malformed regex when the gate is disabled. Python
regex syntax validation does not guarantee bounded matching time or identity accuracy.

**Intentional baseline change:** True was previously ignored. It now rejects standalone
DFU names even when BLACKLIST is empty or customized. No other default value changed,
but activating this old default changes effective automatic admission.
One configurable regex (`REGEX.DFU_PATTERN`) was added. No new retries/writes
or manual-control restrictions were introduced.

CLI: `--app-filter-dfu` / `--no-app-filter-dfu`, `--regex-dfu-pattern`.
Default-namespace ENV: `ASHA_APP_FILTER_DFU`, `ASHA_REGEX_DFU_PATTERN`.

## Window design and sizing (`GTK.DESIGN`, `GTK.WINDOW_*`)

`GTK.DESIGN` selects the window implementation:

* `"original"` (the default) — the ported C++ management design: the
  fixed left/right hearing-aid grids, the combiner section, the
  first-run setup flow (discovery, candidate list, role assignment,
  confirm-and-pair) and the tools row.
* `"legacy"` — the earlier Rust window (`host.rs`): the compact
  status window with the GATT volume row. When nothing is configured
  yet, the first-run setup view takes over REGARDLESS of the setting
  so a fresh install always gets a usable setup screen.

Set it in the config file (`"GTK": {"DESIGN": "legacy"}`), through the
environment (`ASHA_GTK_DESIGN=legacy`) or the flag
(`--gtk-design legacy`). The registry class is `live`: the selection
is resolved when the GUI is built (so it applies when the GUI next
opens; config files are read at startup, not reloaded live).

Window size: `-1` (the default for both `GTK.WINDOW_WIDTH` and
`GTK.WINDOW_HEIGHT`) means NATURAL — the window opens at its
content's measured size and grows with it. An explicit pixel value is
honored as the opening size in either design, but the window can never
shrink its content below the measured minimum. In the original design
the width floor is also `GTK.WINDOW_MIN_WIDTH` (360 by default), the
content is measured at both the natural and floor widths (wrapping
labels differ), and the larger height requirement wins; the legacy
design measures its built content after `set_child` and clamps its
opening size to that minimum. This also silences GTK's
"Trying to measure GtkWindow … but it needs at least …" warning an
undersized fixed height used to print on every configure pass.

## Reconnect authentication failures and bond recovery

A BONDED hearing aid that was reset, re-batteried, or had its pairing
table cleared no longer knows this host's key. Every reconnect then
fails with `br-connection-authentication-failed` /
`org.bluez.Error.AuthenticationTimeout` — and no authorization
setting can fix that: `BLUETOOTH.PAIRING.AGENT.AGENT_AUTO_AUTHORIZE`
(the `DBUS.AGENT_AUTO_AUTHORIZE` spelling is the same option) only
approves NEW Just Works pairings; it cannot repair a broken bond.

`RECONN.BOND_RECOVERY_ENABLED` (default `true`) enables the
controlled repair: when the failure evidence CONFIRMS a lost key
(the "PIN or Key Missing" markers, cross-checked against the mgmt
observer — a mere timeout or an auth refusal without proof never
acts), the stale bond is removed (`Adapter1.RemoveDevice`) and the
device is re-paired automatically. Set it to `false` to pin bonds
irreversibly; the log then explains the likely cause and the remedy
on every classified authentication failure.

## Complete registered catalog

737 registered settings. ENV names below show the default namespace; see ENV.PREFIX exceptions above.

| Setting | Canonical name | Default-namespace ENV | Registered-name CLI | Default |
|---|---|---|---|---|
| `CONTROLLER.OFF_ON_EXIT` | `BLUETOOTH.CONTROLLER.RFKILL.OFF_ON_EXIT` | `ASHA_CONTROLLER_OFF_ON_EXIT` | `--controller-off-on-exit` | `false` |
| `CONTROLLER.RESTART_ENABLED` | `BLUETOOTH.CONTROLLER.RECOVERY.RESTART_ENABLED` | `ASHA_CONTROLLER_RESTART_ENABLED` | `--controller-restart-enabled` | `false` |
| `CONTROLLER.UNBLOCK_ON_FAILURE` | `BLUETOOTH.CONTROLLER.RECOVERY.UNBLOCK_ON_FAILURE` | `ASHA_CONTROLLER_UNBLOCK_ON_FAILURE` | `--controller-unblock-on-failure` | `false` |
| `CONTROLLER.UNBLOCK_ON_LATE_CANCEL` | `BLUETOOTH.CONTROLLER.RECOVERY.UNBLOCK_ON_LATE_CANCEL` | `ASHA_CONTROLLER_UNBLOCK_ON_LATE_CANCEL` | `--controller-unblock-on-late-cancel` | `false` |
| `CONTROLLER.FAILURE_THRESHOLD` | `BLUETOOTH.CONTROLLER.RECOVERY.FAILURE_THRESHOLD` | `ASHA_CONTROLLER_FAILURE_THRESHOLD` | `--controller-failure-threshold` | `3` |
| `CONTROLLER.MAX_RESTARTS` | `BLUETOOTH.CONTROLLER.RECOVERY.MAX_RESTARTS` | `ASHA_CONTROLLER_MAX_RESTARTS` | `--controller-max-restarts` | `0` |
| `CONTROLLER.COMMAND_TIMEOUT` | `BLUETOOTH.CONTROLLER.RFKILL.COMMAND_TIMEOUT` | `ASHA_CONTROLLER_COMMAND_TIMEOUT` | `--controller-command-timeout` | `5.0` |
| `CONTROLLER.STATE_TIMEOUT` | `BLUETOOTH.CONTROLLER.RECOVERY.STATE_TIMEOUT` | `ASHA_CONTROLLER_STATE_TIMEOUT` | `--controller-state-timeout` | `10.0` |
| `CONTROLLER.POLL_INTERVAL` | `BLUETOOTH.CONTROLLER.RECOVERY.POLL_INTERVAL` | `ASHA_CONTROLLER_POLL_INTERVAL` | `--controller-poll-interval` | `0.1` |
| `CONTROLLER.GDBUS_COMMAND` | `BLUETOOTH.CONTROLLER.RFKILL.GDBUS_COMMAND` | `ASHA_CONTROLLER_GDBUS_COMMAND` | `--controller-gdbus-command` | `["gdbus"]` |
| `CONTROLLER.BUSCTL_COMMAND` | `BLUETOOTH.CONTROLLER.RFKILL.BUSCTL_COMMAND` | `ASHA_CONTROLLER_BUSCTL_COMMAND` | `--controller-busctl-command` | `["busctl"]` |
| `CONTROLLER.RFKILL_DEVICE` | `BLUETOOTH.CONTROLLER.RFKILL.RFKILL_DEVICE` | `ASHA_CONTROLLER_RFKILL_DEVICE` | `--controller-rfkill-device` | `"/dev/rfkill"` |
| `CONTROLLER.GNOME_RFKILL_SERVICE` | `BLUETOOTH.CONTROLLER.RFKILL.GNOME_RFKILL_SERVICE` | `ASHA_CONTROLLER_GNOME_RFKILL_SERVICE` | `--controller-gnome-rfkill-service` | `"org.gnome.SettingsDaemon.Rfkill"` |
| `CONTROLLER.GNOME_RFKILL_PATH` | `BLUETOOTH.CONTROLLER.RFKILL.GNOME_RFKILL_PATH` | `ASHA_CONTROLLER_GNOME_RFKILL_PATH` | `--controller-gnome-rfkill-path` | `"/org/gnome/SettingsDaemon/Rfkill"` |
| `CONTROLLER.GNOME_RFKILL_IFACE` | `BLUETOOTH.CONTROLLER.RFKILL.GNOME_RFKILL_IFACE` | `ASHA_CONTROLLER_GNOME_RFKILL_IFACE` | `--controller-gnome-rfkill-iface` | `"org.gnome.SettingsDaemon.Rfkill"` |
| `CONTROLLER.GNOME_AIRPLANE_PROPERTY` | `BLUETOOTH.CONTROLLER.RFKILL.GNOME_AIRPLANE_PROPERTY` | `ASHA_CONTROLLER_GNOME_AIRPLANE_PROPERTY` | `--controller-gnome-airplane-property` | `"BluetoothAirplaneMode"` |
| `CONTROLLER.GNOME_PROPERTIES_IFACE` | `BLUETOOTH.CONTROLLER.RFKILL.GNOME_PROPERTIES_IFACE` | `ASHA_CONTROLLER_GNOME_PROPERTIES_IFACE` | `--controller-gnome-properties-iface` | `"org.freedesktop.DBus.Properties"` |
| `LOCK.CLEANUP_COMMAND_TIMEOUT` | `RUNTIME.LOCK.CLEANUP_COMMAND_TIMEOUT` | `ASHA_LOCK_CLEANUP_COMMAND_TIMEOUT` | `--lock-cleanup-command-timeout` | `10.0` |
| `LOCK.DIR` | `RUNTIME.LOCK.DIR` | `ASHA_LOCK_DIR` | `--lock-dir` | `"/run/user/{uid}/asha_manager"` |
| `LOCK.FILE` | `RUNTIME.LOCK.FILE` | `ASHA_LOCK_FILE` | `--lock-file` | `"process.lock"` |
| `LOCK.STATE_FILE` | `RUNTIME.LOCK.STATE_FILE` | `ASHA_LOCK_STATE_FILE` | `--lock-state-file` | `"process.state"` |
| `LOCK.PERMS` | `RUNTIME.LOCK.PERMS` | `ASHA_LOCK_PERMS` | `--lock-perms` | `"0o600"` |
| `LOCK.FLUSH_DELAY` | `RUNTIME.LOCK.FLUSH_DELAY` | `ASHA_LOCK_FLUSH_DELAY` | `--lock-flush-delay` | `"random:0.05,0.2"` |
| `LOCK.VERSION` | `RUNTIME.LOCK.VERSION` | `ASHA_LOCK_VERSION` | `--lock-version` | `"3.0"` |
| `LOCK.MARK_RESTART_FLAG` | `RUNTIME.LOCK.MARK_RESTART_FLAG` | `ASHA_LOCK_MARK_RESTART_FLAG` | `--lock-mark-restart-flag` | `true` |
| `LOCK.REMOVE_ON_EXIT` | `RUNTIME.LOCK.REMOVE_ON_EXIT` | `ASHA_LOCK_REMOVE_ON_EXIT` | `--lock-remove-on-exit` | `true` |
| `LOCK.FALLBACK_PERMS` | `RUNTIME.LOCK.FALLBACK_PERMS` | `ASHA_LOCK_FALLBACK_PERMS` | `--lock-fallback-perms` | `384` |
| `LOCK.DIR_PERMS` | `RUNTIME.LOCK.DIR_PERMS` | `ASHA_LOCK_DIR_PERMS` | `--lock-dir-perms` | `448` |
| `LOCK.PID_REUSE_THRESHOLD` | `RUNTIME.LOCK.PID_REUSE_THRESHOLD` | `ASHA_LOCK_PID_REUSE_THRESHOLD` | `--lock-pid-reuse-threshold` | `1.0` |
| `LOCK.FLUSH_THREAD_JOIN_TIMEOUT` | `RUNTIME.LOCK.FLUSH_THREAD_JOIN_TIMEOUT` | `ASHA_LOCK_FLUSH_THREAD_JOIN_TIMEOUT` | `--lock-flush-thread-join-timeout` | `2.0` |
| `LOCK.STATE_TMP_SUFFIX` | `RUNTIME.LOCK.STATE_TMP_SUFFIX` | `ASHA_LOCK_STATE_TMP_SUFFIX` | `--lock-state-tmp-suffix` | `".tmp"` |
| `LOCK.OWNER_CMDLINE_MARKERS` | `RUNTIME.LOCK.OWNER_CMDLINE_MARKERS` | `ASHA_LOCK_OWNER_CMDLINE_MARKERS` | `--lock-owner-cmdline-markers` | `["asha_manager"]` |
| `LOCK.OWNER_CMDLINE_SUFFIXES` | `RUNTIME.LOCK.OWNER_CMDLINE_SUFFIXES` | `ASHA_LOCK_OWNER_CMDLINE_SUFFIXES` | `--lock-owner-cmdline-suffixes` | `["__main__.py"]` |
| `LOCK.STATE_ENCODING` | `RUNTIME.LOCK.STATE_ENCODING` | `ASHA_LOCK_STATE_ENCODING` | `--lock-state-encoding` | `"utf-8"` |
| `LOCK.GUI_REOPEN_SIGNAL` | `RUNTIME.LOCK.GUI_REOPEN_SIGNAL` | `ASHA_LOCK_GUI_REOPEN_SIGNAL` | `--lock-gui-reopen-signal` | `"SIGUSR1"` |
| `LOG.FORMAT` | `LOGGING.OUTPUT.FORMAT` | `ASHA_LOG_FORMAT` | `--log-format` | `"%(asctime)s [%(levelname)s] %(message)s"` |
| `LOG.DATE_FORMAT` | `LOGGING.OUTPUT.DATE_FORMAT` | `ASHA_LOG_DATE_FORMAT` | `--log-date-format` | `"%H:%M:%S"` |
| `LOG.CMD_ERROR_PREVIEW_CHARS` | `LOGGING.DIAGNOSTICS.CMD_ERROR_PREVIEW_CHARS` | `ASHA_LOG_CMD_ERROR_PREVIEW_CHARS` | `--log-cmd-error-preview-chars` | `200` |
| `LOG.COLOR_INFO` | `LOGGING.OUTPUT.COLOR_INFO` | `ASHA_LOG_COLOR_INFO` | `--log-color-info` | `"GREEN"` |
| `LOG.COLOR_WARN` | `LOGGING.OUTPUT.COLOR_WARN` | `ASHA_LOG_COLOR_WARN` | `--log-color-warn` | `"YELLOW"` |
| `LOG.COLOR_ERR` | `LOGGING.OUTPUT.COLOR_ERR` | `ASHA_LOG_COLOR_ERR` | `--log-color-err` | `"RED"` |
| `LOG.COLOR_DEBUG` | `LOGGING.OUTPUT.COLOR_DEBUG` | `ASHA_LOG_COLOR_DEBUG` | `--log-color-debug` | `"CYAN"` |
| `LOG.COLOR_CONFIG` | `LOGGING.OUTPUT.COLOR_CONFIG` | `ASHA_LOG_COLOR_CONFIG` | `--log-color-config` | `"MAGENTA"` |
| `LOG.COLOR_ASHA` | `LOGGING.OUTPUT.COLOR_ASHA` | `ASHA_LOG_COLOR_ASHA` | `--log-color-asha` | `"BLUE"` |
| `LOG.COLOR_GATT` | `LOGGING.OUTPUT.COLOR_GATT` | `ASHA_LOG_COLOR_GATT` | `--log-color-gatt` | `"CYAN"` |
| `LOG.COLOR_AUDIO` | `LOGGING.OUTPUT.COLOR_AUDIO` | `ASHA_LOG_COLOR_AUDIO` | `--log-color-audio` | `"MAGENTA"` |
| `LOG.COLOR_RECONN` | `LOGGING.OUTPUT.COLOR_RECONN` | `ASHA_LOG_COLOR_RECONN` | `--log-color-reconn` | `"MAGENTA"` |
| `LOG.COLOR_DELAY` | `LOGGING.OUTPUT.COLOR_DELAY` | `ASHA_LOG_COLOR_DELAY` | `--log-color-delay` | `"CYAN"` |
| `LOG.COLOR_GTK` | `LOGGING.OUTPUT.COLOR_GTK` | `ASHA_LOG_COLOR_GTK` | `--log-color-gtk` | `"CYAN"` |
| `LOG.COLOR_CONN_INFO` | `LOGGING.OUTPUT.COLOR_CONN_INFO` | `ASHA_LOG_COLOR_CONN_INFO` | `--log-color-conn-info` | `"BLUE"` |
| `LOG.COLOR_CONN_SUCCESS` | `LOGGING.OUTPUT.COLOR_CONN_SUCCESS` | `ASHA_LOG_COLOR_CONN_SUCCESS` | `--log-color-conn-success` | `"GREEN"` |
| `LOG.COLOR_CONN_ERROR` | `LOGGING.OUTPUT.COLOR_CONN_ERROR` | `ASHA_LOG_COLOR_CONN_ERROR` | `--log-color-conn-error` | `"RED"` |
| `LOG.COLOR_CONN_WARNING` | `LOGGING.OUTPUT.COLOR_CONN_WARNING` | `ASHA_LOG_COLOR_CONN_WARNING` | `--log-color-conn-warning` | `"YELLOW"` |
| `LOG.COLOR_DEV_PRIMARY` | `LOGGING.OUTPUT.COLOR_DEV_PRIMARY` | `ASHA_LOG_COLOR_DEV_PRIMARY` | `--log-color-dev-primary` | `"GREEN"` |
| `LOG.COLOR_DEV_SECONDARY` | `LOGGING.OUTPUT.COLOR_DEV_SECONDARY` | `ASHA_LOG_COLOR_DEV_SECONDARY` | `--log-color-dev-secondary` | `"YELLOW"` |
| `LOG.COLOR_DEV_DEVICE` | `LOGGING.OUTPUT.COLOR_DEV_DEVICE` | `ASHA_LOG_COLOR_DEV_DEVICE` | `--log-color-dev-device` | `"BLUE"` |
| `LOG.COLOR_PKTLOSS` | `LOGGING.OUTPUT.COLOR_PKTLOSS` | `ASHA_LOG_COLOR_PKTLOSS` | `--log-color-pktloss` | `"YELLOW"` |
| `LOG.REDACT_SENSITIVE` | `LOGGING.OUTPUT.REDACT_SENSITIVE` | `ASHA_LOG_REDACT_SENSITIVE` | `--log-redact-sensitive` | `false` |
| `LOG.REDACT_EXTRA` | `LOGGING.OUTPUT.REDACT_EXTRA` | `ASHA_LOG_REDACT_EXTRA` | `--log-redact-extra` | `[]` |
| `LOG.ZBUS_DEBUG` | `LOGGING.LEVELS.ZBUS_DEBUG` | `ASHA_LOG_ZBUS_DEBUG` | `--log-zbus-debug` | `false` |
| `PP.ENCODING` | `RUNTIME.IO.SUBPROCESS.ENCODING` | `ASHA_PP_ENCODING` | `--pp-encoding` | `"utf-8"` |
| `PP.DECODE_ERRORS` | `RUNTIME.IO.SUBPROCESS.DECODE_ERRORS` | `ASHA_PP_DECODE_ERRORS` | `--pp-decode-errors` | `"replace"` |
| `PP.RESPONSE_DELIMITER` | `RUNTIME.IO.SUBPROCESS.RESPONSE_DELIMITER` | `ASHA_PP_RESPONSE_DELIMITER` | `--pp-response-delimiter` | `"\n"` |
| `PP.COMMAND_TERMINATOR` | `RUNTIME.IO.SUBPROCESS.COMMAND_TERMINATOR` | `ASHA_PP_COMMAND_TERMINATOR` | `--pp-command-terminator` | `"\n"` |
| `PP.DRAIN_TIMEOUT` | `RUNTIME.IO.SUBPROCESS.DRAIN_TIMEOUT` | `ASHA_PP_DRAIN_TIMEOUT` | `--pp-drain-timeout` | `"random:0.3,0.7"` |
| `PP.DRAIN_MAX_LINES` | `RUNTIME.IO.SUBPROCESS.DRAIN_MAX_LINES` | `ASHA_PP_DRAIN_MAX_LINES` | `--pp-drain-max-lines` | `50` |
| `PP.READ_TIMEOUT` | `RUNTIME.IO.SUBPROCESS.READ_TIMEOUT` | `ASHA_PP_READ_TIMEOUT` | `--pp-read-timeout` | `"random:4.0,6.0"` |
| `PP.MAX_LINES` | `RUNTIME.IO.SUBPROCESS.MAX_LINES` | `ASHA_PP_MAX_LINES` | `--pp-max-lines` | `200` |
| `PP.SELECT_TIMEOUT` | `RUNTIME.IO.SUBPROCESS.SELECT_TIMEOUT` | `ASHA_PP_SELECT_TIMEOUT` | `--pp-select-timeout` | `"random:0.03,0.08"` |
| `PP.SEND_SLEEP` | `RUNTIME.IO.SUBPROCESS.SEND_SLEEP` | `ASHA_PP_SEND_SLEEP` | `--pp-send-sleep` | `"random:0.05,0.15"` |
| `PP.TERMINATE_WAIT` | `RUNTIME.IO.SUBPROCESS.TERMINATE_WAIT` | `ASHA_PP_TERMINATE_WAIT` | `--pp-terminate-wait` | `"random:1.5,3.0"` |
| `PP.BUF_SIZE` | `RUNTIME.IO.SUBPROCESS.BUF_SIZE` | `ASHA_PP_BUF_SIZE` | `--pp-buf-size` | `1` |
| `PP.CLOSE_FDS` | `RUNTIME.IO.SUBPROCESS.CLOSE_FDS` | `ASHA_PP_CLOSE_FDS` | `--pp-close-fds` | `true` |
| `PP.PRE_SEND_DRAIN` | `RUNTIME.IO.SUBPROCESS.PRE_SEND_DRAIN` | `ASHA_PP_PRE_SEND_DRAIN` | `--pp-pre-send-drain` | `0.1` |
| `PP.READ_BUF_SIZE` | `RUNTIME.IO.SUBPROCESS.READ_BUF_SIZE` | `ASHA_PP_READ_BUF_SIZE` | `--pp-read-buf-size` | `4096` |
| `BTP.MAX_WORKERS` | `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.POOL.MAX_WORKERS` | `ASHA_BTP_MAX_WORKERS` | `--btp-max-workers` | `3` |
| `BTP.GATT_TIMEOUT` | `BLUETOOTH.GATT.WRITE.GATT_TIMEOUT` | `ASHA_BTP_GATT_TIMEOUT` | `--btp-gatt-timeout` | `"random:6.0,10.0"` |
| `BTP.SERVICES_RESOLVED_TIMEOUT` | `BLUETOOTH.GATT.TRANSPORT.SERVICES_RESOLVED_TIMEOUT` | `ASHA_BTP_SERVICES_RESOLVED_TIMEOUT` | `--btp-services-resolved-timeout` | `""` |
| `BTP.SERVICES_RESOLVED_UUID_HINT` | `BLUETOOTH.GATT.TRANSPORT.SERVICES_RESOLVED_UUID_HINT` | `ASHA_BTP_SERVICES_RESOLVED_UUID_HINT` | `--btp-services-resolved-uuid-hint` | `"0000fdf0-0000-1000-8000-00805f9b34fb"` |
| `BTP.SELECT_TIMEOUT` | `BLUETOOTH.GATT.WRITE.GATT_SELECT_TIMEOUT` | `ASHA_BTP_SELECT_TIMEOUT` | `--btp-select-timeout` | `"random:0.5,1.5"` |
| `BTP.WRITE_DELAY` | `BLUETOOTH.GATT.WRITE.WRITE_DELAY` | `ASHA_BTP_WRITE_DELAY` | `--btp-write-delay` | `"random:0.05,0.15"` |
| `BTP.CONNECT_MARKER` | `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_MARKER` | `ASHA_BTP_CONNECT_MARKER` | `--btp-connect-marker` | `"Connection successful"` |
| `BTP.ALREADY_CONNECTED_MARKER` | `BLUETOOTH.CONNECTION.ATTEMPT.ALREADY_CONNECTED_MARKER` | `ASHA_BTP_ALREADY_CONNECTED_MARKER` | `--btp-already-connected-marker` | `"already connected"` |
| `BTP.IN_PROGRESS_MARKER` | `BLUETOOTH.CONNECTION.ATTEMPT.IN_PROGRESS_MARKER` | `ASHA_BTP_IN_PROGRESS_MARKER` | `--btp-in-progress-marker` | `"org.bluez.Error.InProgress"` |
| `BTP.GATT_SELECT_TIMEOUT` | `BLUETOOTH.GATT.WRITE.GATT_SELECT_TIMEOUT` | `ASHA_BTP_GATT_SELECT_TIMEOUT` | `--btp-gatt-select-timeout` | `"random:0.5,1.5"` |
| `BTP.GATT_WRITE_TIMEOUT` | `BLUETOOTH.GATT.WRITE.GATT_WRITE_TIMEOUT` | `ASHA_BTP_GATT_WRITE_TIMEOUT` | `--btp-gatt-write-timeout` | `"random:2.0,4.0"` |
| `BTP.WRITE_SUCCESS_MARKER` | `BLUETOOTH.GATT.WRITE.WRITE_SUCCESS_MARKER` | `ASHA_BTP_WRITE_SUCCESS_MARKER` | `--btp-write-success-marker` | `"Write successful"` |
| `BTP.BLUETOOTHCTL_CMD` | `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.BLUETOOTHCTL_CMD` | `ASHA_BTP_BLUETOOTHCTL_CMD` | `--btp-bluetoothctl-cmd` | `["bluetoothctl"]` |
| `BTP.ECHO_TIMEOUT` | `BLUETOOTH.GATT.WRITE.ECHO_TIMEOUT` | `ASHA_BTP_ECHO_TIMEOUT` | `--btp-echo-timeout` | `"random:4.0,6.0"` |
| `BTP.MARKER_PREFIX` | `BLUETOOTH.GATT.WRITE.MARKER_PREFIX` | `ASHA_BTP_MARKER_PREFIX` | `--btp-marker-prefix` | `"__ASHA_GATT_WRITE_OK_"` |
| `BTP.GATT_METHOD` | `BLUETOOTH.GATT.WRITE.GATT_METHOD` | `ASHA_BTP_GATT_METHOD` | `--btp-gatt-method` | `"echo"` |
| `BTP.CIRCUIT_THRESHOLD` | `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.POOL.CIRCUIT_THRESHOLD` | `ASHA_BTP_CIRCUIT_THRESHOLD` | `--btp-circuit-threshold` | `5` |
| `BTP.CIRCUIT_COOLDOWN` | `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.POOL.CIRCUIT_COOLDOWN` | `ASHA_BTP_CIRCUIT_COOLDOWN` | `--btp-circuit-cooldown` | `30.0` |
| `BTP.KILL_WAIT_TIMEOUT` | `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.POOL.KILL_WAIT_TIMEOUT` | `ASHA_BTP_KILL_WAIT_TIMEOUT` | `--btp-kill-wait-timeout` | `5.0` |
| `BTP.HK_SETTLE` | `BLUETOOTH.PAIRING.HOUSEKEEPING.HK_SETTLE` | `ASHA_BTP_HK_SETTLE` | `--btp-hk-settle` | `0.4` |
| `BTP.PAIRED_MARKER` | `BLUETOOTH.PAIRING.HOUSEKEEPING.PAIRED_MARKER` | `ASHA_BTP_PAIRED_MARKER` | `--btp-paired-marker` | `"Paired: yes"` |
| `BTP.BONDED_MARKER` | `BLUETOOTH.PAIRING.HOUSEKEEPING.BONDED_MARKER` | `ASHA_BTP_BONDED_MARKER` | `--btp-bonded-marker` | `"Bonded: yes"` |
| `BTP.TRUSTED_MARKER` | `BLUETOOTH.PAIRING.HOUSEKEEPING.TRUSTED_MARKER` | `ASHA_BTP_TRUSTED_MARKER` | `--btp-trusted-marker` | `"Trusted: yes"` |
| `BTP.DISCOVERABLE_OFF_MARKER` | `BLUETOOTH.PAIRING.HOUSEKEEPING.DISCOVERABLE_OFF_MARKER` | `ASHA_BTP_DISCOVERABLE_OFF_MARKER` | `--btp-discoverable-off-marker` | `"Discoverable: no"` |
| `BTP.PAIRABLE_OFF_MARKER` | `BLUETOOTH.PAIRING.HOUSEKEEPING.PAIRABLE_OFF_MARKER` | `ASHA_BTP_PAIRABLE_OFF_MARKER` | `--btp-pairable-off-marker` | `"Pairable: no"` |
| `BTP.SERVICES_RESOLVED_POLL_INTERVAL` | `BLUETOOTH.GATT.TRANSPORT.SERVICES_RESOLVED_POLL_INTERVAL` | `ASHA_BTP_SERVICES_RESOLVED_POLL_INTERVAL` | `--btp-services-resolved-poll-interval` | `0.2` |
| `BTP.DEVICE_NOT_AVAILABLE_MARKER` | `BLUETOOTH.CONNECTION.ATTEMPT.DEVICE_NOT_AVAILABLE_MARKER` | `ASHA_BTP_DEVICE_NOT_AVAILABLE_MARKER` | `--btp-device-not-available-marker` | `"not available"` |
| `BTP.CONNECT_CMD` | `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.CONNECT_CMD` | `ASHA_BTP_CONNECT_CMD` | `--btp-connect-cmd` | `"connect"` |
| `BTP.SHOW_CMD` | `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.SHOW_CMD` | `ASHA_BTP_SHOW_CMD` | `--btp-show-cmd` | `"show"` |
| `BTP.INFO_CMD` | `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.INFO_CMD` | `ASHA_BTP_INFO_CMD` | `--btp-info-cmd` | `"info"` |
| `BTP.PAIR_CMD` | `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.PAIR_CMD` | `ASHA_BTP_PAIR_CMD` | `--btp-pair-cmd` | `"pair"` |
| `BTP.TRUST_CMD` | `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.TRUST_CMD` | `ASHA_BTP_TRUST_CMD` | `--btp-trust-cmd` | `"trust"` |
| `BTP.DISCOVERABLE_OFF_CMD` | `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.DISCOVERABLE_OFF_CMD` | `ASHA_BTP_DISCOVERABLE_OFF_CMD` | `--btp-discoverable-off-cmd` | `"discoverable off"` |
| `BTP.PAIRABLE_OFF_CMD` | `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.PAIRABLE_OFF_CMD` | `ASHA_BTP_PAIRABLE_OFF_CMD` | `--btp-pairable-off-cmd` | `"pairable off"` |
| `BTP.GATT_SELECT_ATTR_CMD` | `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.GATT_SELECT_ATTR_CMD` | `ASHA_BTP_GATT_SELECT_ATTR_CMD` | `--btp-gatt-select-attr-cmd` | `"gatt.select-attribute"` |
| `BTP.GATT_WRITE_CMD` | `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.GATT_WRITE_CMD` | `ASHA_BTP_GATT_WRITE_CMD` | `--btp-gatt-write-cmd` | `"gatt.write"` |
| `BTP.ECHO_CMD` | `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.ECHO_CMD` | `ASHA_BTP_ECHO_CMD` | `--btp-echo-cmd` | `"echo"` |
| `BTP.EXIT_CMD` | `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.EXIT_CMD` | `ASHA_BTP_EXIT_CMD` | `--btp-exit-cmd` | `"exit"` |
| `BTP.CONNECT_FAILURE_RECHECK_S` | `BLUETOOTH.GATT.TRANSPORT.CONNECT_FAILURE_RECHECK_S` | `ASHA_BTP_CONNECT_FAILURE_RECHECK_S` | `--btp-connect-failure-recheck-s` | `2.0` |
| `BTP.CONNECT_IN_PROGRESS_RECHECK_S` | `BLUETOOTH.GATT.TRANSPORT.CONNECT_IN_PROGRESS_RECHECK_S` | `ASHA_BTP_CONNECT_IN_PROGRESS_RECHECK_S` | `--btp-connect-in-progress-recheck-s` | `6.0` |
| `CMD.DEFAULT_TIMEOUT` | `RUNTIME.IO.COMMAND.DEFAULT_TIMEOUT` | `ASHA_CMD_DEFAULT_TIMEOUT` | `--cmd-default-timeout` | `"random:8.0,12.0"` |
| `CMD.DEFAULT_TTL` | `RUNTIME.IO.COMMAND.DEFAULT_TTL` | `ASHA_CMD_DEFAULT_TTL` | `--cmd-default-ttl` | `0.0` |
| `CMD.CACHE_MAX_SIZE` | `RUNTIME.IO.COMMAND.CACHE_MAX_SIZE` | `ASHA_CMD_CACHE_MAX_SIZE` | `--cmd-cache-max-size` | `256` |
| `CMD.MERGE_STDERR` | `RUNTIME.IO.COMMAND.MERGE_STDERR` | `ASHA_CMD_MERGE_STDERR` | `--cmd-merge-stderr` | `true` |
| `CMD.ENCODING` | `RUNTIME.IO.COMMAND.ENCODING` | `ASHA_CMD_ENCODING` | `--cmd-encoding` | `""` |
| `CMD.DECODE_ERRORS` | `RUNTIME.IO.COMMAND.DECODE_ERRORS` | `ASHA_CMD_DECODE_ERRORS` | `--cmd-decode-errors` | `"strict"` |
| `CLEANUP.SIGNAL` | `RUNTIME.CLEANUP.SIGNAL` | `ASHA_CLEANUP_SIGNAL` | `--cleanup-signal` | `"SIGTERM"` |
| `CLEANUP.PROC_NAME` | `RUNTIME.CLEANUP.PROC_NAME` | `ASHA_CLEANUP_PROC_NAME` | `--cleanup-proc-name` | `"asha_pipewire_sink"` |
| `PL.ENABLED` | `AUDIO.PACKET_LOSS.ENABLED` | `ASHA_PL_ENABLED` | `--pl-enabled` | `false` |
| `PL.THRESHOLD` | `AUDIO.PACKET_LOSS.THRESHOLD` | `ASHA_PL_THRESHOLD` | `--pl-threshold` | `3` |
| `PL.STEP` | `AUDIO.PACKET_LOSS.STEP` | `ASHA_PL_STEP` | `--pl-step` | `5` |
| `PL.MAX_LATENCY` | `AUDIO.PACKET_LOSS.MAX_LATENCY` | `ASHA_PL_MAX_LATENCY` | `--pl-max-latency` | `200` |
| `PL.RESET_ON_RECONNECT` | `AUDIO.PACKET_LOSS.RESET_ON_RECONNECT` | `ASHA_PL_RESET_ON_RECONNECT` | `--pl-reset-on-reconnect` | `true` |
| `PL.AFFECT_SINK` | `AUDIO.PACKET_LOSS.AFFECT_SINK` | `ASHA_PL_AFFECT_SINK` | `--pl-affect-sink` | `"asha"` |
| `PL.COOLDOWN` | `AUDIO.PACKET_LOSS.COOLDOWN` | `ASHA_PL_COOLDOWN` | `--pl-cooldown` | `"random:2.0,4.0"` |
| `PL.HISTORY_SIZE` | `AUDIO.PACKET_LOSS.HISTORY_SIZE` | `ASHA_PL_HISTORY_SIZE` | `--pl-history-size` | `50` |
| `PL.DRIFT_LIMIT` | `AUDIO.PACKET_LOSS.DRIFT_LIMIT` | `ASHA_PL_DRIFT_LIMIT` | `--pl-drift-limit` | `6` |
| `PL.SPIKE_THRESHOLD` | `AUDIO.PACKET_LOSS.SPIKE_THRESHOLD` | `ASHA_PL_SPIKE_THRESHOLD` | `--pl-spike-threshold` | `20` |
| `PL.SPIKE_COUNT` | `AUDIO.PACKET_LOSS.SPIKE_COUNT` | `ASHA_PL_SPIKE_COUNT` | `--pl-spike-count` | `2` |
| `PL.RECONNECT_ON_LOSS` | `AUDIO.PACKET_LOSS.RECONNECT_ON_LOSS` | `ASHA_PL_RECONNECT_ON_LOSS` | `--pl-reconnect-on-loss` | `false` |
| `PL.RECONNECT_LOSS_COUNT` | `AUDIO.PACKET_LOSS.RECONNECT_LOSS_COUNT` | `ASHA_PL_RECONNECT_LOSS_COUNT` | `--pl-reconnect-loss-count` | `3` |
| `PL.SUSTAINED_LOSS_SECONDS` | `AUDIO.PACKET_LOSS.SUSTAINED_LOSS_SECONDS` | `ASHA_PL_SUSTAINED_LOSS_SECONDS` | `--pl-sustained-loss-seconds` | `5.0` |
| `PL.RECONNECT_WHEN_MAXED_OUT` | `AUDIO.PACKET_LOSS.RECONNECT_WHEN_MAXED_OUT` | `ASHA_PL_RECONNECT_WHEN_MAXED_OUT` | `--pl-reconnect-when-maxed-out` | `false` |
| `PL.DETECTION_MODE` | `AUDIO.PACKET_LOSS.DETECTION_MODE` | `ASHA_PL_DETECTION_MODE` | `--pl-detection-mode` | `"drift_spike"` |
| `PL.RESET_ON_MANUAL_ADJUST` | `AUDIO.PACKET_LOSS.RESET_ON_MANUAL_ADJUST` | `ASHA_PL_RESET_ON_MANUAL_ADJUST` | `--pl-reset-on-manual-adjust` | `true` |
| `AUDIO.LAT1` | `AUDIO.LATENCY.LAT1` | `ASHA_AUDIO_LAT1` | `--audio-lat1` | `34` |
| `AUDIO.LAT2` | `AUDIO.LATENCY.LAT2` | `ASHA_AUDIO_LAT2` | `--audio-lat2` | `0` |
| `AUDIO.SINK1` | `AUDIO.ROUTING.SINK1` | `ASHA_AUDIO_SINK1` | `--audio-sink1` | `"asha_null"` |
| `AUDIO.SINK2` | `AUDIO.ROUTING.SINK2` | `ASHA_AUDIO_SINK2` | `--audio-sink2` | `"bt_null"` |
| `AUDIO.TARGET1` | `AUDIO.ROUTING.TARGET1` | `ASHA_AUDIO_TARGET1` | `--audio-target1` | `"asha_sink"` |
| `AUDIO.TARGET2` | `AUDIO.ROUTING.TARGET2` | `ASHA_AUDIO_TARGET2` | `--audio-target2` | `"bt_sink"` |
| `AUDIO.DESC1` | `AUDIO.ROUTING.DESC1` | `ASHA_AUDIO_DESC1` | `--audio-desc1` | `"ASHA Null"` |
| `AUDIO.DESC2` | `AUDIO.ROUTING.DESC2` | `ASHA_AUDIO_DESC2` | `--audio-desc2` | `"BT Null"` |
| `AUDIO.DESC3` | `AUDIO.ROUTING.DESC3` | `ASHA_AUDIO_DESC3` | `--audio-desc3` | `"Combined"` |
| `AUDIO.COMB` | `AUDIO.ROUTING.COMB` | `ASHA_AUDIO_COMB` | `--audio-comb` | `"combined_asha"` |
| `AUDIO.CHAN1` | `AUDIO.ROUTING.CHAN1` | `ASHA_AUDIO_CHAN1` | `--audio-chan1` | `"both"` |
| `AUDIO.CHAN2` | `AUDIO.ROUTING.CHAN2` | `ASHA_AUDIO_CHAN2` | `--audio-chan2` | `"both"` |
| `AUDIO.MONITOR_INTERVAL` | `AUDIO.ROUTING.MONITOR_INTERVAL` | `ASHA_AUDIO_MONITOR_INTERVAL` | `--audio-monitor-interval` | `"random:0.8,1.5"` |
| `AUDIO.SINK_WAIT_TIMEOUT` | `AUDIO.ROUTING.SINK_WAIT_TIMEOUT` | `ASHA_AUDIO_SINK_WAIT_TIMEOUT` | `--audio-sink-wait-timeout` | `"random:15.0,25.0"` |
| `AUDIO.SINK_POLL_INTERVAL` | `AUDIO.ROUTING.SINK_POLL_INTERVAL` | `ASHA_AUDIO_SINK_POLL_INTERVAL` | `--audio-sink-poll-interval` | `"random:0.3,0.7"` |
| `AUDIO.SINK_TTL` | `AUDIO.ROUTING.SINK_TTL` | `ASHA_AUDIO_SINK_TTL` | `--audio-sink-ttl` | `"random:1.5,3.0"` |
| `AUDIO.LOOPBACK_VOLUME` | `AUDIO.ROUTING.LOOPBACK_VOLUME` | `ASHA_AUDIO_LOOPBACK_VOLUME` | `--audio-loopback-volume` | `""` |
| `AUDIO.PACTL_CMD` | `AUDIO.ROUTING.PACTL_CMD` | `ASHA_AUDIO_PACTL_CMD` | `--audio-pactl-cmd` | `"pactl"` |
| `AUDIO.MODULE_NULL_SINK` | `AUDIO.ROUTING.MODULE_NULL_SINK` | `ASHA_AUDIO_MODULE_NULL_SINK` | `--audio-module-null-sink` | `"module-null-sink"` |
| `AUDIO.MODULE_LOOPBACK` | `AUDIO.ROUTING.MODULE_LOOPBACK` | `ASHA_AUDIO_MODULE_LOOPBACK` | `--audio-module-loopback` | `"module-loopback"` |
| `AUDIO.MODULE_COMBINE_SINK` | `AUDIO.ROUTING.MODULE_COMBINE_SINK` | `ASHA_AUDIO_MODULE_COMBINE_SINK` | `--audio-module-combine-sink` | `"module-combine-sink"` |
| `AUDIO.CHANNEL_MAP_LEFT` | `AUDIO.ROUTING.CHANNEL_MAP_LEFT` | `ASHA_AUDIO_CHANNEL_MAP_LEFT` | `--audio-channel-map-left` | `"front-left,front-left"` |
| `AUDIO.CHANNEL_MAP_RIGHT` | `AUDIO.ROUTING.CHANNEL_MAP_RIGHT` | `ASHA_AUDIO_CHANNEL_MAP_RIGHT` | `--audio-channel-map-right` | `"front-right,front-right"` |
| `AUDIO.JOIN_TIMEOUT` | `AUDIO.ROUTING.JOIN_TIMEOUT` | `ASHA_AUDIO_JOIN_TIMEOUT` | `--audio-join-timeout` | `"random:1.5,3.0"` |
| `AUDIO.SAVE_ON_APPLY` | `PERSISTENCE.SAVE.SAVE_ON_APPLY` | `ASHA_AUDIO_SAVE_ON_APPLY` | `--audio-save-on-apply` | `true` |
| `AUDIO.RESET_LATENCY_ON_RECONNECT` | `AUDIO.LATENCY.RESET_LATENCY_ON_RECONNECT` | `ASHA_AUDIO_RESET_LATENCY_ON_RECONNECT` | `--audio-reset-latency-on-reconnect` | `false` |
| `AUDIO.ENABLED` | `AUDIO.ROUTING.ENABLED` | `ASHA_AUDIO_ENABLED` | `--audio-enabled` | `true` |
| `AUDIO.ZOMBIE_CLEANUP_INTERVAL` | `AUDIO.ROUTING.ZOMBIE_CLEANUP_INTERVAL` | `ASHA_AUDIO_ZOMBIE_CLEANUP_INTERVAL` | `--audio-zombie-cleanup-interval` | `30.0` |
| `AUDIO.DEFAULT_SINK_TTL` | `AUDIO.ROUTING.DEFAULT_SINK_TTL` | `ASHA_AUDIO_DEFAULT_SINK_TTL` | `--audio-default-sink-ttl` | `0` |
| `AUDIO.PACTL_LOAD_MODULE` | `AUDIO.ROUTING.PACTL_LOAD_MODULE` | `ASHA_AUDIO_PACTL_LOAD_MODULE` | `--audio-pactl-load-module` | `["load-module"]` |
| `AUDIO.PACTL_UNLOAD_MODULE` | `AUDIO.ROUTING.PACTL_UNLOAD_MODULE` | `ASHA_AUDIO_PACTL_UNLOAD_MODULE` | `--audio-pactl-unload-module` | `["unload-module"]` |
| `AUDIO.PACTL_LIST_SHORT_SINKS` | `AUDIO.ROUTING.PACTL_LIST_SHORT_SINKS` | `ASHA_AUDIO_PACTL_LIST_SHORT_SINKS` | `--audio-pactl-list-short-sinks` | `["list", "short", "sinks"]` |
| `AUDIO.PACTL_LIST_SHORT_MODULES` | `AUDIO.ROUTING.PACTL_LIST_SHORT_MODULES` | `ASHA_AUDIO_PACTL_LIST_SHORT_MODULES` | `--audio-pactl-list-short-modules` | `["list", "short", "modules"]` |
| `AUDIO.PACTL_GET_DEFAULT_SINK` | `AUDIO.ROUTING.PACTL_GET_DEFAULT_SINK` | `ASHA_AUDIO_PACTL_GET_DEFAULT_SINK` | `--audio-pactl-get-default-sink` | `["get-default-sink"]` |
| `AUDIO.PACTL_SET_DEFAULT_SINK` | `AUDIO.ROUTING.PACTL_SET_DEFAULT_SINK` | `ASHA_AUDIO_PACTL_SET_DEFAULT_SINK` | `--audio-pactl-set-default-sink` | `["set-default-sink"]` |
| `AUDIO.PACTL_GET_SINK_VOLUME` | `AUDIO.ROUTING.PACTL_GET_SINK_VOLUME` | `ASHA_AUDIO_PACTL_GET_SINK_VOLUME` | `--audio-pactl-get-sink-volume` | `["get-sink-volume"]` |
| `AUDIO.PACTL_SET_SINK_VOLUME` | `AUDIO.ROUTING.PACTL_SET_SINK_VOLUME` | `ASHA_AUDIO_PACTL_SET_SINK_VOLUME` | `--audio-pactl-set-sink-volume` | `["set-sink-volume"]` |
| `AUDIO.PACTL_SINK_PARAM_SOURCE` | `AUDIO.ROUTING.PACTL_SINK_PARAM_SOURCE` | `ASHA_AUDIO_PACTL_SINK_PARAM_SOURCE` | `--audio-pactl-sink-param-source` | `"source"` |
| `AUDIO.PACTL_SINK_PARAM_SINK` | `AUDIO.ROUTING.PACTL_SINK_PARAM_SINK` | `ASHA_AUDIO_PACTL_SINK_PARAM_SINK` | `--audio-pactl-sink-param-sink` | `"sink"` |
| `AUDIO.PACTL_SINK_PARAM_LATENCY_MSEC` | `AUDIO.ROUTING.PACTL_SINK_PARAM_LATENCY_MSEC` | `ASHA_AUDIO_PACTL_SINK_PARAM_LATENCY_MSEC` | `--audio-pactl-sink-param-latency-msec` | `"latency_msec"` |
| `AUDIO.PACTL_SINK_PARAM_VOLUME` | `AUDIO.ROUTING.PACTL_SINK_PARAM_VOLUME` | `ASHA_AUDIO_PACTL_SINK_PARAM_VOLUME` | `--audio-pactl-sink-param-volume` | `"volume"` |
| `AUDIO.PACTL_SINK_PARAM_CHANNEL_MAP` | `AUDIO.ROUTING.PACTL_SINK_PARAM_CHANNEL_MAP` | `ASHA_AUDIO_PACTL_SINK_PARAM_CHANNEL_MAP` | `--audio-pactl-sink-param-channel-map` | `"channel_map"` |
| `AUDIO.PACTL_SINK_PARAM_SINK_NAME` | `AUDIO.ROUTING.PACTL_SINK_PARAM_SINK_NAME` | `ASHA_AUDIO_PACTL_SINK_PARAM_SINK_NAME` | `--audio-pactl-sink-param-sink-name` | `"sink_name"` |
| `AUDIO.PACTL_SINK_PARAM_SLAVES` | `AUDIO.ROUTING.PACTL_SINK_PARAM_SLAVES` | `ASHA_AUDIO_PACTL_SINK_PARAM_SLAVES` | `--audio-pactl-sink-param-slaves` | `"slaves"` |
| `AUDIO.PACTL_SINK_PARAM_DESCRIPTION` | `AUDIO.ROUTING.PACTL_SINK_PARAM_DESCRIPTION` | `ASHA_AUDIO_PACTL_SINK_PARAM_DESCRIPTION` | `--audio-pactl-sink-param-description` | `"device.description"` |
| `AUDIO.PACTL_SINK_PARAM_SOURCE_MONITOR_SUFFIX` | `AUDIO.ROUTING.PACTL_SINK_PARAM_SOURCE_MONITOR_SUFFIX` | `ASHA_AUDIO_PACTL_SINK_PARAM_SOURCE_MONITOR_SUFFIX` | `--audio-pactl-sink-param-source-monitor-suffix` | `".monitor"` |
| `AUDIO.PACTL_SINK_PARAM_VOLUME_SUFFIX` | `AUDIO.ROUTING.PACTL_SINK_PARAM_VOLUME_SUFFIX` | `ASHA_AUDIO_PACTL_SINK_PARAM_VOLUME_SUFFIX` | `--audio-pactl-sink-param-volume-suffix` | `"%"` |
| `AUDIO.ROUTING_RECONCILE_INTERVAL` | `AUDIO.ROUTING.RECONCILE_INTERVAL` | `ASHA_AUDIO_ROUTING_RECONCILE_INTERVAL` | `--audio-routing_reconcile_interval` | `30.0` |
| `AUDIO.ZOMBIE_RECONCILE_INTERVAL` | `AUDIO.ROUTING.ZOMBIE_RECONCILE_INTERVAL` | `ASHA_AUDIO_ZOMBIE_RECONCILE_INTERVAL` | `--audio-zombie_reconcile_interval` | `30.0` |
| `AUDIO.BACKEND` | `AUDIO.BACKEND.MODE` | `ASHA_AUDIO_BACKEND` | `--audio-backend` | `"legacy"` |
| `AUDIO.DUAL_BARRIER` | `AUDIO.DUAL_BARRIER` | `ASHA_AUDIO_DUAL_BARRIER` | `--dual-barrier` | `"strict"` |
| `AUDIO.OUTPUT_VOLUME_MODE` | `AUDIO.OUTPUT_VOLUME_MODE` | `ASHA_AUDIO_OUTPUT_VOLUME_MODE` | `--output-volume-mode` | `"software"` |
| `AUDIO.OUTPUT_VOLUME_DEFAULT` | `AUDIO.OUTPUT_VOLUME_DEFAULT` | `ASHA_AUDIO_OUTPUT_VOLUME_DEFAULT` | `--output-volume-default` | `100` |
| `AUDIO.NATIVE_FALLBACK_POLICY` | `AUDIO.BACKEND.FALLBACK_POLICY` | `ASHA_AUDIO_NATIVE_FALLBACK_POLICY` | `--audio-native-fallback-policy` | `"once"` |
| `AUDIO.ROUTING_MODE` | `AUDIO.ROUTING.MODE` | `ASHA_AUDIO_ROUTING_MODE` | `--audio-routing-mode` | `"legacy"` |
| `AUDIO.TARGET1_MODE` | `AUDIO.ROUTING.TARGET1_MODE` | `ASHA_AUDIO_TARGET1_MODE` | `--audio-target1-mode` | `"name"` |
| `AUDIO.TARGET2_MODE` | `AUDIO.ROUTING.TARGET2_MODE` | `ASHA_AUDIO_TARGET2_MODE` | `--audio-target2-mode` | `"name"` |
| `AUDIO.START_MIN_SIDES` | `AUDIO.ROUTING.START_MIN_SIDES` | `ASHA_AUDIO_START_MIN_SIDES` | `--audio-start-min-sides` | `1` |
| `AUDIO.START_CONCURRENT` | `AUDIO.ROUTING.START_CONCURRENT` | `ASHA_AUDIO_START_CONCURRENT` | `--audio-start-concurrent` | `true` |
| `AUDIO.COMBINER_ENABLED` | `AUDIO.COMBINER_ENABLED` | `ASHA_AUDIO_COMBINER_ENABLED` | `--audio-combiner-enabled` | `false` |
| `AUDIO.COMBINER_TAKE_DEFAULT` | `AUDIO.COMBINER_TAKE_DEFAULT` | `ASHA_AUDIO_COMBINER_TAKE_DEFAULT` | `--audio-combiner-take-default` | `true` |
| `AUDIO.SHARING_ENABLED` | `AUDIO.SHARING_ENABLED` | `ASHA_AUDIO_SHARING_ENABLED` | `--audio-sharing-enabled` | `true` |
| `AUDIO.SHARING_COUNT` | `AUDIO.SHARING_COUNT` | `ASHA_AUDIO_SHARING_COUNT` | `--audio-sharing-count` | `2` |
| `AUDIO.PULSE_BACKOFF_CAP_S` | `AUDIO.PULSE_BACKOFF_CAP_S` | `ASHA_AUDIO_PULSE_BACKOFF_CAP_S` | `--audio-pulse-backoff-cap-s` | `8.0` |
| `AUDIO.PIPEWIRE_CALL_TIMEOUT_S` | `AUDIO.PIPEWIRE_CALL_TIMEOUT_S` | `ASHA_AUDIO_PIPEWIRE_CALL_TIMEOUT_S` | `--audio-pipewire-call-timeout-s` | `30.0` |
| `REGEX.RING_PATTERN` | `ASHA.SINK.PARSER.RING_PATTERN` | `ASHA_REGEX_RING_PATTERN` | `--regex-ring-pattern` | `"Ring Occupancy:\\s*(\\d+)\\s+High:\\s*(\\d+)\\s+Ring Dropped:\\s*(\\d+)\\s+Total:\\s*(\\d+)\\s+Adapter Dropped:\\s*(\\d+)\\s+Total:\\s*(\\d+)\\s+Silence:\\s*(\\d+)\\s+Total:\\s*(\\d+)(?:\\s+Rssi:\\s*(\\d+),\\s*(\\d+))?"` |
| `REGEX.DFU_PATTERN` | `BLUETOOTH.DISCOVERY.FILTERS.DFU_PATTERN` | `ASHA_REGEX_DFU_PATTERN` | `--regex-dfu-pattern` | `"(?i)\\bDFU\\b"` |
| `REGEX.DEVICE_PATTERN` | `BLUETOOTH.DISCOVERY.ENUMERATION.DEVICE_PATTERN` | `ASHA_REGEX_DEVICE_PATTERN` | `--regex-device-pattern` | `"^Device (([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}) (.*)$"` |
| `REGEX.NEW_PATTERN` | `BLUETOOTH.DISCOVERY.SCAN.NEW_PATTERN` | `ASHA_REGEX_NEW_PATTERN` | `--regex-new-pattern` | `"^\\[NEW\\] Device (([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}) (.*)$"` |
| `REGEX.CHG_PATTERN` | `BLUETOOTH.DISCOVERY.SCAN.CHG_PATTERN` | `ASHA_REGEX_CHG_PATTERN` | `--regex-chg-pattern` | `"^\\[CHG\\] Device (([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}) Name: (.*)$"` |
| `REGEX.MAC_PATTERN` | `BLUETOOTH.DISCOVERY.FILTERS.MAC_PATTERN` | `ASHA_REGEX_MAC_PATTERN` | `--regex-mac-pattern` | `"^([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}$"` |
| `REGEX.CRIT_PATTERN` | `ASHA.SINK.PARSER.CRIT_PATTERN` | `ASHA_REGEX_CRIT_PATTERN` | `--regex-crit-pattern` | `"(Connected: false\|Assertion !m_sock\|InProgress\|NoReply\|Timeout was reached\|Failed: Not connected\|Removing Sink)"` |
| `REGEX.READY_PATTERN` | `ASHA.SINK.PARSER.READY_PATTERN` | `ASHA_REGEX_READY_PATTERN` | `--regex-ready-pattern` | `"(Connection Ready Callback Set\|Properties read callback)"` |
| `REGEX.REMOVE_PATTERN` | `ASHA.SINK.PARSER.REMOVE_PATTERN` | `ASHA_REGEX_REMOVE_PATTERN` | `--regex-remove-pattern` | `"Removing bluetooth device\\s+(.+)"` |
| `REGEX.VOLUME_PERCENT` | `AUDIO.ROUTING.VOLUME_PERCENT` | `ASHA_REGEX_VOLUME_PERCENT` | `--regex-volume-percent` | `"Volume:.*?(\\d+)%"` |
| `REGEX.GATT_UUID_SHORT_PATTERN` | `BLUETOOTH.GATT.WRITE.GATT_UUID_SHORT_PATTERN` | `ASHA_REGEX_GATT_UUID_SHORT_PATTERN` | `--regex-gatt-uuid-short-pattern` | `"^[0-9a-fA-F]{4}$"` |
| `REGEX.GATT_UUID_LONG_PATTERN` | `BLUETOOTH.GATT.WRITE.GATT_UUID_LONG_PATTERN` | `ASHA_REGEX_GATT_UUID_LONG_PATTERN` | `--regex-gatt-uuid-long-pattern` | `"^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$"` |
| `REGEX.GATT_VALUE_PATTERN` | `BLUETOOTH.GATT.WRITE.GATT_VALUE_PATTERN` | `ASHA_REGEX_GATT_VALUE_PATTERN` | `--regex-gatt-value-pattern` | `"^(0[xX])?[0-9a-fA-F]+$"` |
| `PARSER.ENCODING` | `ASHA.SINK.PARSER.ENCODING` | `ASHA_PARSER_ENCODING` | `--parser-encoding` | `"utf-8"` |
| `PARSER.LINE_DELIM` | `ASHA.SINK.PARSER.LINE_DELIM` | `ASHA_PARSER_LINE_DELIM` | `--parser-line-delim` | `"\n"` |
| `PARSER.DECODE_ERRORS` | `ASHA.SINK.PARSER.DECODE_ERRORS` | `ASHA_PARSER_DECODE_ERRORS` | `--parser-decode-errors` | `"ignore"` |
| `PARSER.RAW_MIRROR_DECODE_ERRORS` | `ASHA.SINK.PARSER.RAW_MIRROR_DECODE_ERRORS` | `ASHA_PARSER_RAW_MIRROR_DECODE_ERRORS` | `--parser-raw-mirror-decode-errors` | `"replace"` |
| `PARSER.REMOVE_MARKER` | `ASHA.SINK.PARSER.REMOVE_MARKER` | `ASHA_PARSER_REMOVE_MARKER` | `--parser-remove-marker` | `"Removing bluetooth device"` |
| `PARSER.RING_MARKER` | `ASHA.SINK.PARSER.RING_MARKER` | `ASHA_PARSER_RING_MARKER` | `--parser-ring-marker` | `"Ring Occupancy:"` |
| `PARSER.READY_MARKER` | `ASHA.SINK.PARSER.READY_MARKER` | `ASHA_PARSER_READY_MARKER` | `--parser-ready-marker` | `"Properties read callback"` |
| `PARSER.STATE_MARKER` | `ASHA.SINK.PARSER.STATE_MARKER` | `ASHA_PARSER_STATE_MARKER` | `--parser-state-marker` | `"on_change_state"` |
| `PARSER.PAUSED_MARKER` | `ASHA.SINK.PARSER.PAUSED_MARKER` | `ASHA_PARSER_PAUSED_MARKER` | `--parser-paused-marker` | `"PAUSED"` |
| `PARSER.STREAMING_MARKER` | `ASHA.SINK.PARSER.STREAMING_MARKER` | `ASHA_PARSER_STREAMING_MARKER` | `--parser-streaming-marker` | `"STREAMING"` |
| `PARSER.CONNECTED_FALSE_MARKER` | `ASHA.SINK.PARSER.CONNECTED_FALSE_MARKER` | `ASHA_PARSER_CONNECTED_FALSE_MARKER` | `--parser-connected-false-marker` | `"Connected: false"` |
| `PARSER.STATE_NEW_PREFIX` | `ASHA.SINK.PARSER.STATE_NEW_PREFIX` | `ASHA_PARSER_STATE_NEW_PREFIX` | `--parser-state-new-prefix` | `"new: "` |
| `APP.AUDIO_START_MIN_PRIMARY` | `BLUETOOTH.CONNECTION.ATTEMPT.AUDIO_START_MIN_PRIMARY` | `ASHA_APP_AUDIO_START_MIN_PRIMARY` | `--app-audio-start-min-primary` | `1` |
| `APP.AUDIO_START_MIN_SECONDARY` | `BLUETOOTH.CONNECTION.ATTEMPT.AUDIO_START_MIN_SECONDARY` | `ASHA_APP_AUDIO_START_MIN_SECONDARY` | `--app-audio-start-min-secondary` | `1` |
| `APP.TRACE_STALE_AFTER` | `LOGGING.DIAGNOSTICS.TRACE_STALE_AFTER` | `ASHA_APP_TRACE_STALE_AFTER` | `--app-trace-stale-after` | `300.0` |
| `APP.CONFIG_PATH` | `APP.PATHS.CONFIG_PATH` | `ASHA_APP_CONFIG_PATH` | `--app-config-path` | `"~/.config/asha_manager/config.json"` |
| `APP.CONFIG_ENCODING` | `APP.PATHS.CONFIG_ENCODING` | `ASHA_APP_CONFIG_ENCODING` | `--app-config-encoding` | `"utf-8"` |
| `APP.POST_CONNECT_POOL_SIZE` | `BLUETOOTH.CONNECTION.ATTEMPT.POST_CONNECT_POOL_SIZE` | `ASHA_APP_POST_CONNECT_POOL_SIZE` | `--app-post-connect-pool-size` | `4` |
| `APP.AUDIO_START_POOL_SIZE` | `BLUETOOTH.CONNECTION.ATTEMPT.AUDIO_START_POOL_SIZE` | `ASHA_APP_AUDIO_START_POOL_SIZE` | `--app-audio-start-pool-size` | `1` |
| `APP.CONNECT_PROC_KILL_WAIT` | `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_PROC_KILL_WAIT` | `ASHA_APP_CONNECT_PROC_KILL_WAIT` | `--app-connect-proc-kill-wait` | `0.4` |
| `APP.PRE_CONNECT_POLL_INTERVAL` | `BLUETOOTH.CONNECTION.ATTEMPT.PRE_CONNECT_POLL_INTERVAL` | `ASHA_APP_PRE_CONNECT_POLL_INTERVAL` | `--app-pre-connect-poll-interval` | `0.05` |
| `APP.DBUS_PROBE_TIMEOUT` | `BLUETOOTH.CONNECTION.ATTEMPT.DBUS_PROBE_TIMEOUT` | `ASHA_APP_DBUS_PROBE_TIMEOUT` | `--app-dbus-probe-timeout` | `1.0` |
| `APP.CONNECT_FAILURE_COOLDOWN_THRESHOLD` | `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_FAILURE_COOLDOWN_THRESHOLD` | `ASHA_APP_CONNECT_FAILURE_COOLDOWN_THRESHOLD` | `--app-connect-failure-cooldown-threshold` | `1` |
| `APP.CONNECT_FAILURE_HISTORY_MAX` | `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_FAILURE_HISTORY_MAX` | `ASHA_APP_CONNECT_FAILURE_HISTORY_MAX` | `--app-connect-failure-history-max` | `512` |
| `APP.CONNECT_RAW_SNIPPET_CHARS` | `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_RAW_SNIPPET_CHARS` | `ASHA_APP_CONNECT_RAW_SNIPPET_CHARS` | `--app-connect-raw-snippet-chars` | `120` |
| `APP.SECONDARY_SINGLE_DEVICE_MAX` | `APP.SESSION.DEVICES.SECONDARY_SINGLE_DEVICE_MAX` | `ASHA_APP_SECONDARY_SINGLE_DEVICE_MAX` | `--app-secondary-single-device-max` | `1` |
| `APP.EXIT_CODE_STARTUP_FAILED` | `RUNTIME.PROCESS.EXIT_CODE_STARTUP_FAILED` | `ASHA_APP_EXIT_CODE_STARTUP_FAILED` | `--app-exit-code-startup-failed` | `1` |
| `APP.EXIT_CODE_FORCED_SHUTDOWN` | `RUNTIME.PROCESS.EXIT_CODE_FORCED_SHUTDOWN` | `ASHA_APP_EXIT_CODE_FORCED_SHUTDOWN` | `--app-exit-code-forced-shutdown` | `1` |
| `APP.REPO_URL` | `ASHA.SINK.SOURCE.REPO_URL` | `ASHA_APP_REPO_URL` | `--app-repo-url` | `"https://github.com/thewierdnut/asha_pipewire_sink.git"` |
| `APP.CLONE_DIR` | `ASHA.SINK.SOURCE.CLONE_DIR` | `ASHA_APP_CLONE_DIR` | `--app-clone-dir` | `"~/asha_pipewire_sink"` |
| `APP.EXPECTED_COMMIT` | `ASHA.SINK.SOURCE.EXPECTED_COMMIT` | `ASHA_APP_EXPECTED_COMMIT` | `--app-expected-commit` | `""` |
| `APP.VERIFY_COMMIT` | `ASHA.SINK.SOURCE.VERIFY_COMMIT` | `ASHA_APP_VERIFY_COMMIT` | `--app-verify-commit` | `true` |
| `APP.MAX_DEVICES` | `APP.SESSION.DEVICES.MAX_DEVICES` | `ASHA_APP_MAX_DEVICES` | `--app-max-devices` | `2` |
| `APP.PRIORITY_PRIMARY` | `BLUETOOTH.DISCOVERY.FILTERS.PRIORITY_PRIMARY` | `ASHA_APP_PRIORITY_PRIMARY` | `--app-priority-primary` | `true` |
| `APP.SEPARATE_BOOLEAN` | `APP.COMPATIBILITY.SEPARATE_BOOLEAN` | `ASHA_APP_SEPARATE_BOOLEAN` | `--app-separate-boolean` | `false` |
| `APP.FILTER_DFU` | `BLUETOOTH.DISCOVERY.FILTERS.FILTER_DFU` | `ASHA_APP_FILTER_DFU` | `--app-filter-dfu` | `true` |
| `APP.PRE_CONNECT_DELAY` | `BLUETOOTH.CONNECTION.ATTEMPT.PRE_CONNECT_DELAY` | `ASHA_APP_PRE_CONNECT_DELAY` | `--app-pre-connect-delay` | `"random:1.5,2.5"` |
| `APP.RETRY_DELAY` | `BLUETOOTH.CONNECTION.ATTEMPT.RETRY_DELAY` | `ASHA_APP_RETRY_DELAY` | `--app-retry-delay` | `"random:0.4,1.0"` |
| `APP.DEFAULT_RETRY_INTERVAL` | `APP.COMPATIBILITY.RESERVED.DEFAULT_RETRY_INTERVAL` | `ASHA_APP_DEFAULT_RETRY_INTERVAL` | `--app-default-retry-interval` | `0.0` |
| `APP.MAX_TIMEOUT` | `APP.COMPATIBILITY.RESERVED.MAX_TIMEOUT` | `ASHA_APP_MAX_TIMEOUT` | `--app-max-timeout` | `"random:600,1200"` |
| `APP.CONNECT_ATTEMPT_TIMEOUT` | `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_ATTEMPT_TIMEOUT` | `ASHA_APP_CONNECT_ATTEMPT_TIMEOUT` | `--app-connect-attempt-timeout` | `"random:25.0,45.0"` |
| `APP.TIMEOUT_QS` | `ASHA.STREAM.READINESS.TIMEOUT_QS` | `ASHA_APP_TIMEOUT_QS` | `--app-timeout-qs` | `30` |
| `APP.DEBUG` | `LOGGING.LEVELS.DEBUG` | `ASHA_APP_DEBUG` | `--app-debug` | `false` |
| `APP.CONNECT_MAX_RETRIES` | `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_MAX_RETRIES` | `ASHA_APP_CONNECT_MAX_RETRIES` | `--app-connect-max-retries` | `2` |
| `APP.MAIN_LOOP_TICK` | `RUNTIME.PROCESS.MAIN_LOOP_TICK` | `ASHA_APP_MAIN_LOOP_TICK` | `--app-main-loop-tick` | `0.5` |
| `APP.JOIN_TIMEOUT` | `RUNTIME.SHUTDOWN.JOIN_TIMEOUT` | `ASHA_APP_JOIN_TIMEOUT` | `--app-join-timeout` | `2.0` |
| `APP.PAIR_TRUST_ALL` | `BLUETOOTH.PAIRING.HOUSEKEEPING.PAIR_TRUST_ALL` | `ASHA_APP_PAIR_TRUST_ALL` | `--app-pair-trust-all` | `true` |
| `APP.PAIR_TRUST_MACS` | `BLUETOOTH.PAIRING.HOUSEKEEPING.PAIR_TRUST_MACS` | `ASHA_APP_PAIR_TRUST_MACS` | `--app-pair-trust-macs` | `[]` |
| `APP.REMOVE_ON_TIMEOUT` | `BLUETOOTH.CONNECTION.REMOVAL.REMOVE_ON_TIMEOUT` | `ASHA_APP_REMOVE_ON_TIMEOUT` | `--app-remove-on-timeout` | `false` |
| `APP.PRIMARY_DEVICES` | `APP.SESSION.DEVICES.PRIMARY_DEVICES` | `ASHA_APP_PRIMARY_DEVICES` | `--app-primary-devices` | `[]` |
| `APP.SECONDARY_DEVICES` | `APP.SESSION.DEVICES.SECONDARY_DEVICES` | `ASHA_APP_SECONDARY_DEVICES` | `--app-secondary-devices` | `[]` |
| `APP.POLL_DEVICES_ENABLED` | `BLUETOOTH.DISCOVERY.SCAN.POLL_DEVICES_ENABLED` | `ASHA_APP_POLL_DEVICES_ENABLED` | `--app-poll-devices-enabled` | `true` |
| `APP.SECONDARY_MAX_CONNECTIONS` | `APP.SESSION.DEVICES.SECONDARY_MAX_CONNECTIONS` | `ASHA_APP_SECONDARY_MAX_CONNECTIONS` | `--app-secondary-max-connections` | `0` |
| `APP.SECONDARY_SINGLE_DEVICE_MODE` | `APP.SESSION.DEVICES.SECONDARY_SINGLE_DEVICE_MODE` | `ASHA_APP_SECONDARY_SINGLE_DEVICE_MODE` | `--app-secondary-single-device-mode` | `true` |
| `APP.ALLOW_MAC_REPLACEMENT` | `BLUETOOTH.CONNECTION.ATTEMPT.ALLOW_MAC_REPLACEMENT` | `ASHA_APP_ALLOW_MAC_REPLACEMENT` | `--app-allow-mac-replacement` | `true` |
| `APP.USE_DAEMON_THREADS` | `RUNTIME.PROCESS.USE_DAEMON_THREADS` | `ASHA_APP_USE_DAEMON_THREADS` | `--app-use-daemon-threads` | `true` |
| `APP.EXIT_CODE_LOCK_FAILED` | `RUNTIME.PROCESS.EXIT_CODE_LOCK_FAILED` | `ASHA_APP_EXIT_CODE_LOCK_FAILED` | `--app-exit-code-lock-failed` | `2` |
| `APP.EXIT_CODE_NO_DEVICES` | `RUNTIME.PROCESS.EXIT_CODE_NO_DEVICES` | `ASHA_APP_EXIT_CODE_NO_DEVICES` | `--app-exit-code-no-devices` | `3` |
| `APP.EXIT_CODE_SUCCESS` | `RUNTIME.PROCESS.EXIT_CODE_SUCCESS` | `ASHA_APP_EXIT_CODE_SUCCESS` | `--app-exit-code-success` | `0` |
| `APP.EXIT_CODE_CONFIG_ERROR` | `RUNTIME.PROCESS.EXIT_CODE_CONFIG_ERROR` | `ASHA_APP_EXIT_CODE_CONFIG_ERROR` | `--app-exit-code-config-error` | `4` |
| `APP.CLEAN_STATE` | `APP.SESSION.MODE.CLEAN_STATE` | `ASHA_APP_CLEAN_STATE` | `--app-clean-state` | `false` |
| `APP.PAIR_MODE` | `APP.SESSION.MODE.PAIR_MODE` | `ASHA_APP_PAIR_MODE` | `--app-pair-mode` | `false` |
| `APP.DISABLE_ADVERTISEMENT` | `APP.SESSION.MODE.DISABLE_ADVERTISEMENT` | `ASHA_APP_DISABLE_ADVERTISEMENT` | `--app-disable-advertisement` | `false` |
| `APP.RESET_ON_FAILURE` | `APP.SESSION.MODE.RESET_ON_FAILURE` | `ASHA_APP_RESET_ON_FAILURE` | `--app-reset-on-failure` | `false` |
| `APP.ENABLE_BLUETOOTH` | `APP.SESSION.MODE.ENABLE_BLUETOOTH` | `ASHA_APP_ENABLE_BLUETOOTH` | `--app-enable-bluetooth` | `false` |
| `APP.MANUAL_PAIRING` | `APP.SESSION.MODE.MANUAL_PAIRING` | `ASHA_APP_MANUAL_PAIRING` | `--app-manual-pairing` | `false` |
| `APP.LOUDNESS` | `APP.SESSION.MODE.LOUDNESS` | `ASHA_APP_LOUDNESS` | `--app-loudness` | `false` |
| `APP.PRIMARY_ONLY` | `APP.SESSION.MODE.PRIMARY_ONLY` | `ASHA_APP_PRIMARY_ONLY` | `--app-primary-only` | `false` |
| `APP.SECONDARY_ONLY` | `APP.SESSION.MODE.SECONDARY_ONLY` | `ASHA_APP_SECONDARY_ONLY` | `--app-secondary-only` | `false` |
| `APP.RECONNECT` | `APP.SESSION.MODE.RECONNECT` | `ASHA_APP_RECONNECT` | `--app-reconnect` | `false` |
| `APP.DISCONNECT_ON_EXIT` | `APP.SESSION.MODE.DISCONNECT_ON_EXIT` | `ASHA_APP_DISCONNECT_ON_EXIT` | `--app-disconnect-on-exit` | `false` |
| `APP.CONFIG_TMP_SUFFIX` | `PERSISTENCE.SAVE.CONFIG_TMP_SUFFIX` | `ASHA_APP_CONFIG_TMP_SUFFIX` | `--app-config-tmp-suffix` | `".tmp"` |
| `APP.JSON_INDENT` | `PERSISTENCE.SAVE.JSON_INDENT` | `ASHA_APP_JSON_INDENT` | `--app-json-indent` | `2` |
| `APP.SUPPRESS_RESTART_DURING_PARTIAL_RESTART` | `ASHA.SINK.LIFECYCLE.SUPPRESS_RESTART_DURING_PARTIAL_RESTART` | `ASHA_APP_SUPPRESS_RESTART_DURING_PARTIAL_RESTART` | `--app-suppress-restart-during-partial-restart` | `true` |
| `APP.RECONNECT_POOL_MAX_WORKERS` | `BLUETOOTH.CONNECTION.ATTEMPT.RECONNECT_POOL_MAX_WORKERS` | `ASHA_APP_RECONNECT_POOL_MAX_WORKERS` | `--app-reconnect-pool-max-workers` | `4` |
| `APP.MAX_CONCURRENT_CONNECT_ATTEMPTS` | `BLUETOOTH.CONNECTION.ATTEMPT.MAX_CONCURRENT_CONNECT_ATTEMPTS` | `ASHA_APP_MAX_CONCURRENT_CONNECT_ATTEMPTS` | `--app-max-concurrent-connect-attempts` | `2` |
| `APP.CONNECT_FAILURE_COOLDOWN` | `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_FAILURE_COOLDOWN` | `ASHA_APP_CONNECT_FAILURE_COOLDOWN` | `--app-connect-failure-cooldown` | `30.0` |
| `APP.CONNECT_WORKER_POOL_SIZE` | `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_WORKER_POOL_SIZE` | `ASHA_APP_CONNECT_WORKER_POOL_SIZE` | `--app-connect-worker-pool-size` | `4` |
| `APP.SCAN_THREAD_JOIN_TIMEOUT` | `BLUETOOTH.DISCOVERY.SCAN.SCAN_THREAD_JOIN_TIMEOUT` | `ASHA_APP_SCAN_THREAD_JOIN_TIMEOUT` | `--app-scan-thread-join-timeout` | `5.0` |
| `APP.READER_THREAD_JOIN_TIMEOUT` | `ASHA.SINK.PROCESS.READER_THREAD_JOIN_TIMEOUT` | `ASHA_APP_READER_THREAD_JOIN_TIMEOUT` | `--app-reader-thread-join-timeout` | `2.0` |
| `APP.PARSER_MAX_BUF_SIZE` | `ASHA.SINK.PARSER.PARSER_MAX_BUF_SIZE` | `ASHA_APP_PARSER_MAX_BUF_SIZE` | `--app-parser-max-buf-size` | `65536` |
| `APP.PROCESSED_TTL` | `BLUETOOTH.DISCOVERY.SCAN.PROCESSED_TTL` | `ASHA_APP_PROCESSED_TTL` | `--app-processed-ttl` | `0.0` |
| `APP.SETCAP_TIMEOUT` | `ASHA.SINK.BUILD.SETCAP_TIMEOUT` | `ASHA_APP_SETCAP_TIMEOUT` | `--app-setcap-timeout` | `10.0` |
| `APP.SAVE_CONFIG_COOLDOWN` | `PERSISTENCE.SAVE.SAVE_CONFIG_COOLDOWN` | `ASHA_APP_SAVE_CONFIG_COOLDOWN` | `--app-save-config-cooldown` | `1.0` |
| `APP.HEALTH_CHECK_INTERVAL` | `RUNTIME.PROCESS.HEALTH_CHECK_INTERVAL` | `ASHA_APP_HEALTH_CHECK_INTERVAL` | `--app-health-check-interval` | `30.0` |
| `APP.ENABLE_ASYNC_LOOP` | `BLUETOOTH.CONNECTION.ATTEMPT.ENABLE_ASYNC_LOOP` | `ASHA_APP_ENABLE_ASYNC_LOOP` | `--app-enable-async-loop` | `true` |
| `APP.ASYNC_LOOP_JOIN_TIMEOUT` | `RUNTIME.SHUTDOWN.ASYNC_LOOP_JOIN_TIMEOUT` | `ASHA_APP_ASYNC_LOOP_JOIN_TIMEOUT` | `--app-async-loop-join-timeout` | `2.0` |
| `APP.ASYNC_EXECUTOR_JOIN_TIMEOUT` | `RUNTIME.SHUTDOWN.ASYNC_EXECUTOR_JOIN_TIMEOUT` | `ASHA_APP_ASYNC_EXECUTOR_JOIN_TIMEOUT` | `--app-async-executor-join-timeout` | `1.0` |
| `APP.ASYNC_TASK_CANCEL_DRAIN_TIMEOUT` | `RUNTIME.SHUTDOWN.ASYNC_TASK_CANCEL_DRAIN_TIMEOUT` | `ASHA_APP_ASYNC_TASK_CANCEL_DRAIN_TIMEOUT` | `--app-async-task-cancel-drain-timeout` | `0.5` |
| `APP.ASHA_MONITOR_SELECT_TIMEOUT` | `ASHA.SINK.PROCESS.ASHA_MONITOR_SELECT_TIMEOUT` | `ASHA_APP_ASHA_MONITOR_SELECT_TIMEOUT` | `--app-asha-monitor-select-timeout` | `0.5` |
| `APP.ASHA_MONITOR_READ_BUF_SIZE` | `ASHA.SINK.PROCESS.ASHA_MONITOR_READ_BUF_SIZE` | `ASHA_APP_ASHA_MONITOR_READ_BUF_SIZE` | `--app-asha-monitor-read-buf-size` | `4096` |
| `APP.ASHA_MONITOR_LIFECYCLE_JOIN_TIMEOUT` | `ASHA.SINK.PROCESS.ASHA_MONITOR_LIFECYCLE_JOIN_TIMEOUT` | `ASHA_APP_ASHA_MONITOR_LIFECYCLE_JOIN_TIMEOUT` | `--app-asha-monitor-lifecycle-join-timeout` | `5.0` |
| `APP.SCANNER_MAX_PROCESSED_SIZE` | `BLUETOOTH.DISCOVERY.SCAN.SCANNER_MAX_PROCESSED_SIZE` | `ASHA_APP_SCANNER_MAX_PROCESSED_SIZE` | `--app-scanner-max-processed-size` | `1000` |
| `APP.SCANNER_SELECT_TIMEOUT` | `BLUETOOTH.DISCOVERY.SCAN.SCANNER_SELECT_TIMEOUT` | `ASHA_APP_SCANNER_SELECT_TIMEOUT` | `--app-scanner-select-timeout` | `0.5` |
| `APP.SCANNER_READ_BUF_SIZE` | `BLUETOOTH.DISCOVERY.SCAN.SCANNER_READ_BUF_SIZE` | `ASHA_APP_SCANNER_READ_BUF_SIZE` | `--app-scanner-read-buf-size` | `4096` |
| `APP.SCANNER_PROC_WAIT_TIMEOUT` | `BLUETOOTH.DISCOVERY.SCAN.SCANNER_PROC_WAIT_TIMEOUT` | `ASHA_APP_SCANNER_PROC_WAIT_TIMEOUT` | `--app-scanner-proc-wait-timeout` | `2.0` |
| `APP.CONNECT_SEMAPHORE_TIMEOUT` | `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_SEMAPHORE_TIMEOUT` | `ASHA_APP_CONNECT_SEMAPHORE_TIMEOUT` | `--app-connect-semaphore-timeout` | `5.0` |
| `APP.CONNECT_ASYNC_TIMEOUT_BUFFER` | `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_ASYNC_TIMEOUT_BUFFER` | `ASHA_APP_CONNECT_ASYNC_TIMEOUT_BUFFER` | `--app-connect-async-timeout-buffer` | `2.0` |
| `APP.HEALTH_JOIN_TIMEOUT` | `RUNTIME.PROCESS.HEALTH_JOIN_TIMEOUT` | `ASHA_APP_HEALTH_JOIN_TIMEOUT` | `--app-health-join-timeout` | `2.0` |
| `APP.SHUTDOWN_JOIN_TIMEOUT` | `RUNTIME.SHUTDOWN.SHUTDOWN_JOIN_TIMEOUT` | `ASHA_APP_SHUTDOWN_JOIN_TIMEOUT` | `--app-shutdown-join-timeout` | `30.0` |
| `APP.SHUTDOWN_WATCHDOG_TIMEOUT` | `RUNTIME.SHUTDOWN.SHUTDOWN_WATCHDOG_TIMEOUT` | `ASHA_APP_SHUTDOWN_WATCHDOG_TIMEOUT` | `--app-shutdown-watchdog-timeout` | `30.0` |
| `APP.LANGUAGE` | `I18N.LANGUAGE` | `ASHA_APP_LANGUAGE` | `--app-language` | `""` |
| `APP.FIRST_ATTEMPT_NO_DELAY` | `BLUETOOTH.CONNECTION.ATTEMPT.FIRST_ATTEMPT_NO_DELAY` | `ASHA_APP_FIRST_ATTEMPT_NO_DELAY` | `--app-first-attempt-no-delay` | `true` |
| `APP.DEVICE_LIFECYCLE_LOG` | `LOGGING.DIAGNOSTICS.DEVICE_LIFECYCLE` | `ASHA_APP_DEVICE_LIFECYCLE_LOG` | `--app-device-lifecycle-log` | `false` |
| `APP.CONNECT_ADAPTER_WAIT_BUDGET_S` | `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_ADAPTER_WAIT_BUDGET_S` | `ASHA_APP_CONNECT_ADAPTER_WAIT_BUDGET_S` | `--app-connect-adapter-wait-budget-s` | `120.0` |
| `APP.CONNECT_IN_PROGRESS_FREE_RETRIES` | `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_IN_PROGRESS_FREE_RETRIES` | `ASHA_APP_CONNECT_IN_PROGRESS_FREE_RETRIES` | `--app-connect-in-progress-free-retries` | `3` |
| `APP.CONNECT_REFUSED_BACKOFF_MULTIPLIER` | `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_REFUSED_BACKOFF_MULTIPLIER` | `ASHA_APP_CONNECT_REFUSED_BACKOFF_MULTIPLIER` | `--app-connect-refused-backoff-multiplier` | `1.5` |
| `APP.CONNECT_REFUSED_BACKOFF_CAP_X` | `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_REFUSED_BACKOFF_CAP_X` | `ASHA_APP_CONNECT_REFUSED_BACKOFF_CAP_X` | `--app-connect-refused-backoff-cap-x` | `4.0` |
| `ENV.PRI_O_KEY` | `RUNTIME.ENV.PRI_O_KEY` | `ASHA_ENV_PRI_O_KEY` | `--env-pri-o-key` | `"PRI_O"` |
| `ENV.SEC_O_KEY` | `RUNTIME.ENV.SEC_O_KEY` | `ASHA_ENV_SEC_O_KEY` | `--env-sec-o-key` | `"SEC_O"` |
| `ENV.DELAY_SECONDS_KEY` | `RUNTIME.ENV.DELAY_SECONDS_KEY` | `ASHA_ENV_DELAY_SECONDS_KEY` | `--env-delay-seconds-key` | `"ASHA_DELAY_CONNECTION_SECONDS"` |
| `ENV.TRUTHY_VALUES` | `RUNTIME.ENV.TRUTHY_VALUES` | `ASHA_ENV_TRUTHY_VALUES` | `--env-truthy-values` | `["1", "true", "yes", "on"]` |
| `ENV.FALSY_VALUES` | `RUNTIME.ENV.FALSY_VALUES` | `ASHA_ENV_FALSY_VALUES` | `--env-falsy-values` | `["0", "false", "no", "off"]` |
| `ENV.PREFIX` | `RUNTIME.ENV.PREFIX` | `ASHA_ENV_PREFIX` | `--env-prefix` | `"ASHA_"` |
| `ENV.GATT_VOLUME_OVERRIDE_KEY` | `RUNTIME.ENV.GATT_VOLUME_OVERRIDE_KEY` | `ASHA_ENV_GATT_VOLUME_OVERRIDE_KEY` | `--env-gatt-volume-override-key` | `"ASHA_GATT_VOLUME_OVERRIDE"` |
| `ENV.DBUS_TRACE_KEY` | `RUNTIME.ENV.DBUS_TRACE_KEY` | `ASHA_ENV_DBUS_TRACE_KEY` | `--env-dbus-trace-key` | `"ASHA_DBUS_TRACE"` |
| `ENV.LOCK_FD_KEY` | `RUNTIME.ENV.LOCK_FD_KEY` | `ASHA_ENV_LOCK_FD_KEY` | `--env-lock-fd-key` | `"_ASHA_LOCK_FD"` |
| `ENV.LOCK_PATH_KEY` | `RUNTIME.ENV.LOCK_PATH_KEY` | `ASHA_ENV_LOCK_PATH_KEY` | `--env-lock-path-key` | `"_ASHA_LOCK_PATH"` |
| `ENV.CLI_OVER_ENV` | `RUNTIME.ENV.CLI_OVER_ENV` | `ASHA_ENV_CLI_OVER_ENV` | `--env-cli-over-env` | `false` |
| `RECONN.SECONDARY_ENABLED` | `BLUETOOTH.CONNECTION.RECONNECT.SECONDARY_ENABLED` | `ASHA_RECONN_SECONDARY_ENABLED` | `--reconn-secondary-enabled` | `true` |
| `RECONN.SECONDARY_MODE` | `BLUETOOTH.CONNECTION.RECONNECT.SECONDARY_MODE` | `ASHA_RECONN_SECONDARY_MODE` | `--reconn-secondary-mode` | `"incremental"` |
| `RECONN.SECONDARY_INITIAL_DELAY` | `BLUETOOTH.CONNECTION.RECONNECT.SECONDARY_INITIAL_DELAY` | `ASHA_RECONN_SECONDARY_INITIAL_DELAY` | `--reconn-secondary-initial-delay` | `5.0` |
| `RECONN.SECONDARY_MAX_DELAY` | `BLUETOOTH.CONNECTION.RECONNECT.SECONDARY_MAX_DELAY` | `ASHA_RECONN_SECONDARY_MAX_DELAY` | `--reconn-secondary-max-delay` | `60.0` |
| `RECONN.SECONDARY_MAX_ATTEMPTS` | `BLUETOOTH.CONNECTION.RECONNECT.SECONDARY_MAX_ATTEMPTS` | `ASHA_RECONN_SECONDARY_MAX_ATTEMPTS` | `--reconn-secondary-max-attempts` | `10` |
| `RECONN.SECONDARY_BACKOFF_MULTIPLIER` | `BLUETOOTH.CONNECTION.RECONNECT.SECONDARY_BACKOFF_MULTIPLIER` | `ASHA_RECONN_SECONDARY_BACKOFF_MULTIPLIER` | `--reconn-secondary-backoff-multiplier` | `1.5` |
| `RECONN.SECONDARY_RETRY_ATTEMPTS` | `BLUETOOTH.CONNECTION.RECONNECT.SECONDARY_RETRY_ATTEMPTS` | `ASHA_RECONN_SECONDARY_RETRY_ATTEMPTS` | `--reconn-secondary-retry-attempts` | `2` |
| `RECONN.APPLY_GATT_ON_RECONNECT` | `BLUETOOTH.CONNECTION.RECONNECT.APPLY_GATT_ON_RECONNECT` | `ASHA_RECONN_APPLY_GATT_ON_RECONNECT` | `--reconn-apply-gatt-on-reconnect` | `true` |
| `RECONN.PARTIAL_RESTART_CLEAR_DEVICES` | `BLUETOOTH.CONNECTION.RECONNECT.PARTIAL_RESTART_CLEAR_DEVICES` | `ASHA_RECONN_PARTIAL_RESTART_CLEAR_DEVICES` | `--reconn-partial-restart-clear-devices` | `true` |
| `RECONN.PARTIAL_RESTART_CLEAR_PROCESSED` | `BLUETOOTH.CONNECTION.RECONNECT.PARTIAL_RESTART_CLEAR_PROCESSED` | `ASHA_RECONN_PARTIAL_RESTART_CLEAR_PROCESSED` | `--reconn-partial-restart-clear-processed` | `true` |
| `RECONN.TOTAL_TIMEOUT` | `BLUETOOTH.CONNECTION.RECONNECT.TOTAL_TIMEOUT` | `ASHA_RECONN_TOTAL_TIMEOUT` | `--reconn-total-timeout` | `30.0` |
| `RECONN.ASYNC_TIMEOUT_BUFFER` | `BLUETOOTH.CONNECTION.RECONNECT.ASYNC_TIMEOUT_BUFFER` | `ASHA_RECONN_ASYNC_TIMEOUT_BUFFER` | `--reconn-async-timeout-buffer` | `5.0` |
| `RECONN.IMMEDIATE_FIRST` | `RECONNECT.WORKER.IMMEDIATE.FIRST` | `ASHA_RECONN_IMMEDIATE_FIRST` | `--reconn-immediate-first` | `true` |
| `RECONN.PRIMARY_ENABLED` | `BLUETOOTH.CONNECTION.RECONNECT.PRIMARY_ENABLED` | `ASHA_RECONN_PRIMARY_ENABLED` | `--reconn-primary-enabled` | `false` |
| `RECONN.PERSISTENT_RECOVERY` | `BLUETOOTH.CONNECTION.RECONNECT.PERSISTENT_RECOVERY` | `ASHA_RECONN_PERSISTENT_RECOVERY` | `--reconn-persistent-recovery` | `true` |
| `RECONN.PRESENCE_POKE_MIN_INTERVAL` | `BLUETOOTH.CONNECTION.RECONNECT.PRESENCE_POKE_MIN_INTERVAL` | `ASHA_RECONN_PRESENCE_POKE_MIN_INTERVAL` | `--reconn-presence-poke-min-interval` | `3.0` |
| `RECONN.MGMT_OBSERVER` | `BLUETOOTH.CONNECTION.RECONNECT.MGMT_OBSERVER` | `ASHA_RECONN_MGMT_OBSERVER` | `--reconn-mgmt-observer` | `true` |
| `RECONN.BOND_RECOVERY_ENABLED` | `BLUETOOTH.CONNECTION.RECONNECT.BOND_RECOVERY_ENABLED` | `ASHA_RECONN_BOND_RECOVERY_ENABLED` | `--reconn-bond-recovery-enabled` | `true` |
| `RECONN.ADAPTER_OFF_BUDGET_S` | `BLUETOOTH.CONNECTION.RECONNECT.ADAPTER_OFF_BUDGET_S` | `ASHA_RECONN_ADAPTER_OFF_BUDGET_S` | `--reconn-adapter-off-budget-s` | `600.0` |
| `RECONN.IN_PROGRESS_FREE_RETRIES` | `BLUETOOTH.CONNECTION.RECONNECT.IN_PROGRESS_FREE_RETRIES` | `ASHA_RECONN_IN_PROGRESS_FREE_RETRIES` | `--reconn-in-progress-free-retries` | `3` |
| `RECONN.WAIT_SAFETY_SLICE_S` | `BLUETOOTH.CONNECTION.RECONNECT.WAIT_SAFETY_SLICE_S` | `ASHA_RECONN_WAIT_SAFETY_SLICE_S` | `--reconn-wait-safety-slice-s` | `30.0` |
| `DELAY.CONNECTION_ENABLED` | `BLUETOOTH.CONNECTION.DELAY.CONNECTION_ENABLED` | `ASHA_DELAY_CONNECTION_ENABLED` | `--delay-connection-enabled` | `false` |
| `DELAY.CONNECTION_SECONDS` | `BLUETOOTH.CONNECTION.DELAY.CONNECTION_SECONDS` | `ASHA_DELAY_CONNECTION_SECONDS` | `--delay-connection-seconds` | `5.0` |
| `DELAY.ONLY_AFTER_BOTH` | `BLUETOOTH.CONNECTION.DELAY.ONLY_AFTER_BOTH` | `ASHA_DELAY_ONLY_AFTER_BOTH` | `--delay-only-after-both` | `true` |
| `DELAY.APPLY_TO` | `BLUETOOTH.CONNECTION.DELAY.APPLY_TO` | `ASHA_DELAY_APPLY_TO` | `--delay-apply-to` | `"all"` |
| `DELAY.RESET_AFTER_DISCONNECT` | `BLUETOOTH.CONNECTION.DELAY.RESET_AFTER_DISCONNECT` | `ASHA_DELAY_RESET_AFTER_DISCONNECT` | `--delay-reset-after-disconnect` | `true` |
| `GTK.GATT_ROW_MAX_WIDTH` | `UI.GATT.GATT_ROW_MAX_WIDTH` | `ASHA_GTK_GATT_ROW_MAX_WIDTH` | `--gtk-gatt-row-max-width` | `480` |
| `GTK.GATT_ONLY_TITLE` | `UI.GATT.GATT_ONLY_TITLE` | `ASHA_GTK_GATT_ONLY_TITLE` | `--gtk-gatt-only-title` | `"ASHA GATT Control"` |
| `GTK.GATT.ALLOW` | `UI.GATT.ALLOW` | `ASHA_GTK_GATT_ALLOW` | `--gtk-gatt-allow` | `true` |
| `GTK.GATT.VOLUME_ID` | `UI.GATT.VOLUME_ID` | `ASHA_GTK_GATT_VOLUME_ID` | `--gtk-gatt-volume-id` | `"00e4ca9e-ab14-41e4-8823-f9e70c7e91df"` |
| `GTK.GATT.VOLUME_SEC_ID` | `UI.GATT.VOLUME_SEC_ID` | `ASHA_GTK_GATT_VOLUME_SEC_ID` | `--gtk-gatt-volume-sec-id` | `"00e4ca9e-ab14-41e4-8823-f9e70c7e91df"` |
| `GTK.GATT.VOLUME_VALUE` | `UI.GATT.VOLUME_VALUE` | `ASHA_GTK_GATT_VOLUME_VALUE` | `--gtk-gatt-volume-value` | `"0xff"` |
| `GTK.GATT.TRIGGER_MODE` | `UI.GATT.TRIGGER_MODE` | `ASHA_GTK_GATT_TRIGGER_MODE` | `--gtk-gatt-trigger-mode` | `"fixed"` |
| `GTK.GATT.TRIGGER_DURATION` | `UI.GATT.TRIGGER_DURATION` | `ASHA_GTK_GATT_TRIGGER_DURATION` | `--gtk-gatt-trigger-duration` | `0.0` |
| `GTK.GATT.FREQUENCY_INT` | `UI.GATT.FREQUENCY_INT` | `ASHA_GTK_GATT_FREQUENCY_INT` | `--gtk-gatt-frequency-int` | `1` |
| `GTK.GATT.RESOLUTION_STRATEGY` | `UI.GATT.RESOLUTION_STRATEGY` | `ASHA_GTK_GATT_RESOLUTION_STRATEGY` | `--gtk-gatt-resolution-strategy` | `"fresh_per_write"` |
| `GTK.GATT.WRITE_TIMEOUT` | `UI.GATT.WRITE_TIMEOUT` | `ASHA_GTK_GATT_WRITE_TIMEOUT` | `--gtk-gatt-write-timeout` | `4.0` |
| `GTK.GATT.READ_TIMEOUT` | `UI.GATT.READ_TIMEOUT` | `ASHA_GTK_GATT_READ_TIMEOUT` | `--gtk-gatt-read-timeout` | `4.0` |
| `GTK.ENABLED` | `UI.APPLICATION.ENABLED` | `ASHA_GTK_ENABLED` | `--gtk-enabled` | `false` |
| `GTK.WIDGET_CREATE_TIMEOUT` | `UI.GTK.WIDGET_CREATE_TIMEOUT` | `ASHA_GTK_WIDGET_CREATE_TIMEOUT` | `--gtk-widget-create-timeout` | `5.0` |
| `GTK.WIDGET_POLL_INTERVAL` | `UI.GTK.WIDGET_POLL_INTERVAL` | `ASHA_GTK_WIDGET_POLL_INTERVAL` | `--gtk-widget-poll-interval` | `0.05` |
| `GTK.RESTART_CLOSE_TIMEOUT` | `UI.GTK.RESTART_CLOSE_TIMEOUT` | `ASHA_GTK_RESTART_CLOSE_TIMEOUT` | `--gtk-restart-close-timeout` | `3.0` |
| `GTK.THREAD_JOIN_TIMEOUT` | `UI.GTK.THREAD_JOIN_TIMEOUT` | `ASHA_GTK_THREAD_JOIN_TIMEOUT` | `--gtk-thread-join-timeout` | `3.0` |
| `GTK.UI_POLL_INTERVAL` | `UI.GTK.UI_POLL_INTERVAL` | `ASHA_GTK_UI_POLL_INTERVAL` | `--gtk-ui-poll-interval` | `0.1` |
| `GTK.KEEP_ON_RECONNECT` | `UI.APPLICATION.KEEP_ON_RECONNECT` | `ASHA_GTK_KEEP_ON_RECONNECT` | `--gtk-keep-on-reconnect` | `false` |
| `GTK.WINDOW_TITLE` | `UI.GTK.WINDOW_TITLE` | `ASHA_GTK_WINDOW_TITLE` | `--gtk-window-title` | `"ASHA Latency Control"` |
| `GTK.RESTART_BUTTON_LABEL` | `UI.GTK.RESTART_BUTTON_LABEL` | `ASHA_GTK_RESTART_BUTTON_LABEL` | `--gtk-restart-button-label` | `"Restart GUI"` |
| `GTK.DEVICES_NONE_TEXT` | `UI.GTK.DEVICES_NONE_TEXT` | `ASHA_GTK_DEVICES_NONE_TEXT` | `--gtk-devices-none-text` | `"Devices: none"` |
| `GTK.DEVICES_PREFIX` | `UI.GTK.DEVICES_PREFIX` | `ASHA_GTK_DEVICES_PREFIX` | `--gtk-devices-prefix` | `"Devices: "` |
| `GTK.APPLY_BUTTON_LABEL` | `UI.GTK.APPLY_BUTTON_LABEL` | `ASHA_GTK_APPLY_BUTTON_LABEL` | `--gtk-apply-button-label` | `"Apply"` |
| `GTK.RESET_BUTTON_LABEL` | `UI.GTK.RESET_BUTTON_LABEL` | `ASHA_GTK_RESET_BUTTON_LABEL` | `--gtk-reset-button-label` | `"Reset to startup"` |
| `GTK.RESET_BUTTON_TOOLTIP` | `UI.GTK.RESET_BUTTON_TOOLTIP` | `ASHA_GTK_RESET_BUTTON_TOOLTIP` | `--gtk-reset-button-tooltip` | `"Restore resolved startup configuration (ENV/CLI/file), not factory defaults"` |
| `GTK.LATENCY_HEADING` | `UI.GTK.LATENCY_HEADING` | `ASHA_GTK_LATENCY_HEADING` | `--gtk-latency-heading` | `"Latency Settings (ms)"` |
| `GTK.GATT_VOLUME_HEADING` | `UI.GATT.GATT_VOLUME_HEADING` | `ASHA_GTK_GATT_VOLUME_HEADING` | `--gtk-gatt-volume-heading` | `"GATT Volume (hex)"` |
| `GTK.GATT_TRIGGER_LABEL` | `UI.GATT.GATT_TRIGGER_LABEL` | `ASHA_GTK_GATT_TRIGGER_LABEL` | `--gtk-gatt-trigger-label` | `"Trigger GATT"` |
| `GTK.GATT_INVALID_PLACEHOLDER` | `UI.GATT.GATT_INVALID_PLACEHOLDER` | `ASHA_GTK_GATT_INVALID_PLACEHOLDER` | `--gtk-gatt-invalid-placeholder` | `"Invalid configured volume"` |
| `GTK.GATT_VOLUME_TOOLTIP` | `UI.GATT.GATT_VOLUME_TOOLTIP` | `ASHA_GTK_GATT_VOLUME_TOOLTIP` | `--gtk-gatt-volume-tooltip` | `"Configured automatic ASHA volume (GATT.VOLUME_VALUE); not write confirmation"` |
| `GTK.GATT_MIXED_PLACEHOLDER` | `UI.GATT.GATT_MIXED_PLACEHOLDER` | `ASHA_GTK_GATT_MIXED_PLACEHOLDER` | `--gtk-gatt-mixed-placeholder` | `"Different device values"` |
| `GTK.GATT_UNREADABLE_PLACEHOLDER` | `UI.GATT.GATT_UNREADABLE_PLACEHOLDER` | `ASHA_GTK_GATT_UNREADABLE_PLACEHOLDER` | `--gtk-gatt-unreadable-placeholder` | `"Read unavailable"` |
| `GTK.GATT_APPLIED_TOOLTIP_HEADER` | `UI.GATT.GATT_APPLIED_TOOLTIP_HEADER` | `ASHA_GTK_GATT_APPLIED_TOOLTIP_HEADER` | `--gtk-gatt-applied-tooltip-header` | `"Last applied (backend-confirmed, not readback):"` |
| `GTK.GATT_READY_TEXT` | `UI.GATT.GATT_READY_TEXT` | `ASHA_GTK_GATT_READY_TEXT` | `--gtk-gatt-ready-text` | `"Ready: manual GATT can be triggered"` |
| `GTK.GATT_BUSY_TEXT` | `UI.GATT.GATT_BUSY_TEXT` | `ASHA_GTK_GATT_BUSY_TEXT` | `--gtk-gatt-busy-text` | `"Not ready: Bluetooth startup/restart/shutdown in progress"` |
| `GTK.GATT_SETTINGS_ERROR_PREFIX` | `UI.GATT.GATT_SETTINGS_ERROR_PREFIX` | `ASHA_GTK_GATT_SETTINGS_ERROR_PREFIX` | `--gtk-gatt-settings-error-prefix` | `"Not ready"` |
| `GTK.GATT_DISABLED_TEXT` | `UI.GATT.GATT_DISABLED_TEXT` | `ASHA_GTK_GATT_DISABLED_TEXT` | `--gtk-gatt-disabled-text` | `"Not ready: manual GATT is disabled"` |
| `GTK.GATT_NO_DEVICES_TEXT` | `UI.GATT.GATT_NO_DEVICES_TEXT` | `ASHA_GTK_GATT_NO_DEVICES_TEXT` | `--gtk-gatt-no-devices-text` | `"Not ready: no connected devices"` |
| `GTK.GATT_UNAVAILABLE_TEXT` | `UI.GATT.GATT_UNAVAILABLE_TEXT` | `ASHA_GTK_GATT_UNAVAILABLE_TEXT` | `--gtk-gatt-unavailable-text` | `"Not ready: manual GATT controller unavailable"` |
| `GTK.GATT_ENTRY_INVALID_TEXT` | `UI.GATT.GATT_ENTRY_INVALID_TEXT` | `ASHA_GTK_GATT_ENTRY_INVALID_TEXT` | `--gtk-gatt-entry-invalid-text` | `"Not ready: enter one hex byte"` |
| `GTK.GATT_EMPTY_ENTRY_STATUS` | `UI.GATT.GATT_EMPTY_ENTRY_STATUS` | `ASHA_GTK_GATT_EMPTY_ENTRY_STATUS` | `--gtk-gatt-empty-entry-status` | `"Enter a hex volume value"` |
| `GTK.GATT_INVALID_ENTRY_STATUS` | `UI.GATT.GATT_INVALID_ENTRY_STATUS` | `ASHA_GTK_GATT_INVALID_ENTRY_STATUS` | `--gtk-gatt-invalid-entry-status` | `"Enter one hex byte, e.g. 0xE0"` |
| `GTK.GATT_QUEUED_TEMPLATE` | `UI.GATT.GATT_QUEUED_TEMPLATE` | `ASHA_GTK_GATT_QUEUED_TEMPLATE` | `--gtk-gatt-queued-template` | `"Queued: {volume}"` |
| `GTK.GATT_INVALID_VOLUME_STATUS` | `UI.GATT.GATT_INVALID_VOLUME_STATUS` | `ASHA_GTK_GATT_INVALID_VOLUME_STATUS` | `--gtk-gatt-invalid-volume-status` | `"Volume must be one hex byte, e.g. 0xE0"` |
| `GTK.GATT_DISABLED_STATUS` | `UI.GATT.GATT_DISABLED_STATUS` | `ASHA_GTK_GATT_DISABLED_STATUS` | `--gtk-gatt-disabled-status` | `"GTK GATT is disabled"` |
| `GTK.GATT_NO_DEVICES_STATUS` | `UI.GATT.GATT_NO_DEVICES_STATUS` | `ASHA_GTK_GATT_NO_DEVICES_STATUS` | `--gtk-gatt-no-devices-status` | `"No connected devices"` |
| `GTK.GATT_BUSY_STATUS` | `UI.GATT.GATT_BUSY_STATUS` | `ASHA_GTK_GATT_BUSY_STATUS` | `--gtk-gatt-busy-status` | `"Bluetooth startup/restart/shutdown in progress"` |
| `GTK.GATT_SUPERSEDED_STATUS` | `UI.GATT.GATT_SUPERSEDED_STATUS` | `ASHA_GTK_GATT_SUPERSEDED_STATUS` | `--gtk-gatt-superseded-status` | `"Unsent GTK GATT writes canceled"` |
| `GTK.GATT_DISCONNECTED_STATUS` | `UI.GATT.GATT_DISCONNECTED_STATUS` | `ASHA_GTK_GATT_DISCONNECTED_STATUS` | `--gtk-gatt-disconnected-status` | `"Device disconnected before GTK GATT write"` |
| `GTK.GATT_UNCONFIRMED_STOP_STATUS` | `UI.GATT.GATT_UNCONFIRMED_STOP_STATUS` | `ASHA_GTK_GATT_UNCONFIRMED_STOP_STATUS` | `--gtk-gatt-unconfirmed-stop-status` | `"Write not confirmed; remaining repetitions stopped"` |
| `GTK.GATT_COMPLETED_TEMPLATE` | `UI.GATT.GATT_COMPLETED_TEMPLATE` | `ASHA_GTK_GATT_COMPLETED_TEMPLATE` | `--gtk-gatt-completed-template` | `"Completed: {volume} ({written} write(s))"` |
| `GTK.GATT_BOOKKEEPING_ERROR_PREFIX` | `UI.GATT.GATT_BOOKKEEPING_ERROR_PREFIX` | `ASHA_GTK_GATT_BOOKKEEPING_ERROR_PREFIX` | `--gtk-gatt-bookkeeping-error-prefix` | `"Backend confirmed; bookkeeping error"` |
| `GTK.GATT_NOT_ATTEMPTED_PREFIX` | `UI.GATT.GATT_NOT_ATTEMPTED_PREFIX` | `ASHA_GTK_GATT_NOT_ATTEMPTED_PREFIX` | `--gtk-gatt-not-attempted-prefix` | `"Not attempted"` |
| `GTK.GATT_UNCONFIRMED_PREFIX` | `UI.GATT.GATT_UNCONFIRMED_PREFIX` | `ASHA_GTK_GATT_UNCONFIRMED_PREFIX` | `--gtk-gatt-unconfirmed-prefix` | `"Write not confirmed"` |
| `GTK.WINDOW_WIDTH` | `UI.GTK.WINDOW_WIDTH` | `ASHA_GTK_WINDOW_WIDTH` | `--gtk-window-width` | `-1` |
| `GTK.WINDOW_HEIGHT` | `UI.GTK.WINDOW_HEIGHT` | `ASHA_GTK_WINDOW_HEIGHT` | `--gtk-window-height` | `-1` |
| `GTK.LATENCY_MIN` | `UI.GTK.LATENCY_MIN` | `ASHA_GTK_LATENCY_MIN` | `--gtk-latency-min` | `0` |
| `GTK.LATENCY_MAX` | `UI.GTK.LATENCY_MAX` | `ASHA_GTK_LATENCY_MAX` | `--gtk-latency-max` | `500` |
| `GTK.LATENCY_STEP` | `UI.GTK.LATENCY_STEP` | `ASHA_GTK_LATENCY_STEP` | `--gtk-latency-step` | `1` |
| `GTK.MARGIN` | `UI.GTK.MARGIN` | `ASHA_GTK_MARGIN` | `--gtk-margin` | `10` |
| `GTK.LAYOUT_SPACING` | `UI.GTK.LAYOUT_SPACING` | `ASHA_GTK_LAYOUT_SPACING` | `--gtk-layout-spacing` | `10` |
| `GTK.GATT_VOLUME_ENTRY_MAX_LEN` | `UI.GATT.GATT_VOLUME_ENTRY_MAX_LEN` | `ASHA_GTK_GATT_VOLUME_ENTRY_MAX_LEN` | `--gtk-gatt-volume-entry-max-len` | `10` |
| `GTK.WINDOW_READY_POLL_SLICE` | `UI.GTK.WINDOW_READY_POLL_SLICE` | `ASHA_GTK_WINDOW_READY_POLL_SLICE` | `--gtk-window-ready-poll-slice` | `0.1` |
| `GTK.DESIGN` | `UI.APPLICATION.DESIGN` | `ASHA_GTK_DESIGN` | `--gtk-design` | `"original"` |
| `GTK.SHOW_LATENCY_CONTROLS` | `UI.GTK.SHOW_LATENCY_CONTROLS` | `ASHA_GTK_SHOW_LATENCY_CONTROLS` | `--gtk-show-latency-controls` | `false` |
| `GTK.ORIGINAL_VOLUME_THROTTLE_MS` | `UI.GTK.ORIGINAL_VOLUME_THROTTLE_MS` | `ASHA_GTK_ORIGINAL_VOLUME_THROTTLE_MS` | `--gtk-original-volume-throttle-ms` | `500` |
| `GTK.WINDOW_MIN_WIDTH` | `UI.GTK.WINDOW_MIN_WIDTH` | `ASHA_GTK_WINDOW_MIN_WIDTH` | `--gtk-window-min-width` | `360` |
| `GTK.SHOW_MICROPHONE` | `UI.GTK.SHOW_MICROPHONE` | `ASHA_GTK_SHOW_MICROPHONE` | `--gtk-show-microphone` | `true` |
| `GTK_APP.APPLICATION_ID` | `UI.APPLICATION.APPLICATION_ID` | `ASHA_GTK_APP_APPLICATION_ID` | `--gtk-app-application-id` | `"com.asha.manager"` |
| `BLACKLIST` | `BLUETOOTH.DISCOVERY.BLACKLIST.NAME_SUBSTRINGS` | `ASHA_BLACKLIST` | `--blacklist` | `["Example Hearing Aid DFU"]` |
| `ASHA.STARTUP_DELAY` | `ASHA.SINK.STARTUP.STARTUP_DELAY` | `ASHA_ASHA_STARTUP_DELAY` | `--asha-startup-delay` | `0.5` |
| `ASHA.STARTUP_READY_MARKER` | `ASHA.SINK.STARTUP.STARTUP_READY_MARKER` | `ASHA_ASHA_STARTUP_READY_MARKER` | `--asha-startup-ready-marker` | `""` |
| `ASHA.STARTUP_READY_TIMEOUT` | `ASHA.SINK.STARTUP.STARTUP_READY_TIMEOUT` | `ASHA_ASHA_STARTUP_READY_TIMEOUT` | `--asha-startup-ready-timeout` | `10.0` |
| `ASHA.TERMINATE_GRACE` | `ASHA.SINK.LIFECYCLE.TERMINATE_GRACE` | `ASHA_ASHA_TERMINATE_GRACE` | `--asha-terminate-grace` | `1.0` |
| `ASHA.TERMINATE_POLL` | `ASHA.SINK.LIFECYCLE.TERMINATE_POLL` | `ASHA_ASHA_TERMINATE_POLL` | `--asha-terminate-poll` | `0.1` |
| `ASHA.SELECT_TIMEOUT` | `ASHA.SINK.STARTUP.SELECT_TIMEOUT` | `ASHA_ASHA_SELECT_TIMEOUT` | `--asha-select-timeout` | `0.1` |
| `ASHA.READ_BUF_SIZE` | `ASHA.SINK.STARTUP.READ_BUF_SIZE` | `ASHA_ASHA_READ_BUF_SIZE` | `--asha-read-buf-size` | `1024` |
| `ASHA.TARGET_DIR` | `ASHA.SINK.SOURCE.TARGET_DIR` | `ASHA_ASHA_TARGET_DIR` | `--asha-target-dir` | `""` |
| `ASHA.EXECUTABLE_CANDIDATES` | `ASHA.SINK.SOURCE.EXECUTABLE_CANDIDATES` | `ASHA_ASHA_EXECUTABLE_CANDIDATES` | `--asha-executable-candidates` | `["asha-sink-app", "asha_pipewire_sink", "asha"]` |
| `ASHA.ARGS` | `ASHA.SINK.ARGS.ARGS` | `ASHA_ASHA_ARGS` | `--asha-args` | `["--buffer_algorithm", "threaded", "--phy2m", "--timeout", "200"]` |
| `ASHA.EXTRA_ARGS` | `ASHA.SINK.ARGS.EXTRA_ARGS` | `ASHA_ASHA_EXTRA_ARGS` | `--asha-extra-args` | `[]` |
| `ASHA.SINK_VOLUME` | `ASHA.VOLUME.SINK.SINK_VOLUME` | `ASHA_ASHA_SINK_VOLUME` | `--asha-sink-volume` | `-64` |
| `ASHA.STARTUP_VOLUME_ENABLED` | `ASHA.VOLUME.SINK.STARTUP_ENABLED` | `ASHA_ASHA_STARTUP_VOLUME_ENABLED` | `--asha-startup-volume-enabled` | `true` |
| `ASHA.STARTUP_VOLUME_VALUE` | `ASHA.VOLUME.SINK.STARTUP_VALUE` | `ASHA_ASHA_STARTUP_VOLUME_VALUE` | `--asha-startup-volume-value` | `"0xC0"` |
| `ASHA.VOLUME_BYTE_BASE` | `ASHA.VOLUME.ENCODING.VOLUME_BYTE_BASE` | `ASHA_ASHA_VOLUME_BYTE_BASE` | `--asha-volume-byte-base` | `16` |
| `ASHA.VOLUME_BYTE_SIGN_BOUNDARY` | `ASHA.VOLUME.ENCODING.VOLUME_BYTE_SIGN_BOUNDARY` | `ASHA_ASHA_VOLUME_BYTE_SIGN_BOUNDARY` | `--asha-volume-byte-sign-boundary` | `128` |
| `ASHA.VOLUME_BYTE_MODULUS` | `ASHA.VOLUME.ENCODING.VOLUME_BYTE_MODULUS` | `ASHA_ASHA_VOLUME_BYTE_MODULUS` | `--asha-volume-byte-modulus` | `256` |
| `ASHA.VOLUME_BYTE_FORMAT` | `ASHA.VOLUME.ENCODING.VOLUME_BYTE_FORMAT` | `ASHA_ASHA_VOLUME_BYTE_FORMAT` | `--asha-volume-byte-format` | `"0x%02X"` |
| `ASHA.TERMINATE_SIGNAL` | `ASHA.SINK.LIFECYCLE.TERMINATE_SIGNAL` | `ASHA_ASHA_TERMINATE_SIGNAL` | `--asha-terminate-signal` | `"SIGTERM"` |
| `ASHA.FORCE_KILL_SIGNAL` | `ASHA.SINK.LIFECYCLE.FORCE_KILL_SIGNAL` | `ASHA_ASHA_FORCE_KILL_SIGNAL` | `--asha-force-kill-signal` | `"SIGKILL"` |
| `ASHA.KILL_SETTLE_DELAY` | `ASHA.SINK.LIFECYCLE.KILL_SETTLE_DELAY` | `ASHA_ASHA_KILL_SETTLE_DELAY` | `--asha-kill-settle-delay` | `1.0` |
| `ASHA.CRITICAL_RESTART` | `ASHA.SINK.LIFECYCLE.CRITICAL_RESTART` | `ASHA_ASHA_CRITICAL_RESTART` | `--asha-critical-restart` | `true` |
| `ASHA.RESTART_ON_CRITICAL` | `ASHA.SINK.LIFECYCLE.RESTART_ON_CRITICAL` | `ASHA_ASHA_RESTART_ON_CRITICAL` | `--asha-restart-on-critical` | `true` |
| `ASHA.RESTART_SINK_ON_STREAMING_TRANSITION` | `ASHA.SINK.LIFECYCLE.RESTART_SINK_ON_STREAMING_TRANSITION` | `ASHA_ASHA_RESTART_SINK_ON_STREAMING_TRANSITION` | `--asha-restart-sink-on-streaming-transition` | `false` |
| `ASHA.RESTART_SINK_MIN_PAUSE_SECONDS` | `ASHA.SINK.LIFECYCLE.RESTART_SINK_MIN_PAUSE_SECONDS` | `ASHA_ASHA_RESTART_SINK_MIN_PAUSE_SECONDS` | `--asha-restart-sink-min-pause-seconds` | `30.0` |
| `ASHA.TIMEOUT_TEARDOWN` | `ASHA.SINK.LIFECYCLE.TIMEOUT_TEARDOWN` | `ASHA_ASHA_TIMEOUT_TEARDOWN` | `--asha-timeout-teardown` | `true` |
| `ASHA.AUTO_BUILD` | `ASHA.SINK.SOURCE.AUTO_BUILD` | `ASHA_ASHA_AUTO_BUILD` | `--asha-auto-build` | `false` |
| `ASHA.SINK_SOURCE` | `ASHA.SINK.SOURCE.SINK_SOURCE` | `ASHA_ASHA_SINK_SOURCE` | `--asha-sink-source` | `"external"` |
| `ASHA.AUTO_SETCAP` | `ASHA.SINK.BUILD.AUTO_SETCAP` | `ASHA_ASHA_AUTO_SETCAP` | `--asha-auto-setcap` | `false` |
| `ASHA.CMAKE_ARGS` | `ASHA.SINK.BUILD.CMAKE_ARGS` | `ASHA_ASHA_CMAKE_ARGS` | `--asha-cmake-args` | `[".."]` |
| `ASHA.MAKE_ARGS` | `ASHA.SINK.BUILD.MAKE_ARGS` | `ASHA_ASHA_MAKE_ARGS` | `--asha-make-args` | `[]` |
| `ASHA.SETCAP_CMD` | `ASHA.SINK.BUILD.SETCAP_CMD` | `ASHA_ASHA_SETCAP_CMD` | `--asha-setcap-cmd` | `["sudo", "/usr/sbin/setcap", "cap_net_raw=ep"]` |
| `ASHA.WRAPPER_CMD` | `ASHA.SINK.ARGS.WRAPPER_CMD` | `ASHA_ASHA_WRAPPER_CMD` | `--asha-wrapper-cmd` | `["stdbuf", "-oL"]` |
| `ASHA.USE_PTY` | `ASHA.SINK.PROCESS.USE_PTY` | `ASHA_ASHA_USE_PTY` | `--asha-use-pty` | `true` |
| `ASHA.USE_PROCESS_GROUP` | `ASHA.SINK.PROCESS.USE_PROCESS_GROUP` | `ASHA_ASHA_USE_PROCESS_GROUP` | `--asha-use-process-group` | `true` |
| `ASHA.CLOSE_FDS` | `ASHA.SINK.PROCESS.CLOSE_FDS` | `ASHA_ASHA_CLOSE_FDS` | `--asha-close-fds` | `true` |
| `ASHA.KILL_EXISTING_DEADLINE` | `ASHA.SINK.LIFECYCLE.KILL_EXISTING_DEADLINE` | `ASHA_ASHA_KILL_EXISTING_DEADLINE` | `--asha-kill-existing-deadline` | `10.0` |
| `ASHA.KILL_POLL_INTERVAL` | `ASHA.SINK.LIFECYCLE.KILL_POLL_INTERVAL` | `ASHA_ASHA_KILL_POLL_INTERVAL` | `--asha-kill-poll-interval` | `0.2` |
| `ASHA.KILL_RETRY_COUNT` | `ASHA.SINK.LIFECYCLE.KILL_RETRY_COUNT` | `ASHA_ASHA_KILL_RETRY_COUNT` | `--asha-kill-retry-count` | `10` |
| `ASHA.TERMINATE_WAIT_TIMEOUT` | `ASHA.SINK.LIFECYCLE.TERMINATE_WAIT_TIMEOUT` | `ASHA_ASHA_TERMINATE_WAIT_TIMEOUT` | `--asha-terminate-wait-timeout` | `3.0` |
| `ASHA.POST_SIGKILL_WAIT_TIMEOUT` | `ASHA.SINK.LIFECYCLE.POST_SIGKILL_WAIT_TIMEOUT` | `ASHA_ASHA_POST_SIGKILL_WAIT_TIMEOUT` | `--asha-post-sigkill-wait-timeout` | `2.0` |
| `ASHA.PERSIST_ON_EXIT` | `ASHA.SINK.LIFECYCLE.PERSIST_ON_EXIT` | `ASHA_ASHA_PERSIST_ON_EXIT` | `--asha-persist-on-exit` | `false` |
| `ASHA.DRAIN_SELECT_CAP` | `ASHA.SINK.PROCESS.DRAIN_SELECT_CAP` | `ASHA_ASHA_DRAIN_SELECT_CAP` | `--asha-drain-select-cap` | `0.2` |
| `ASHA.SHUTDOWN_SIGNAL` | `ASHA.SINK.LIFECYCLE.SHUTDOWN_SIGNAL` | `ASHA_ASHA_SHUTDOWN_SIGNAL` | `--asha-shutdown-signal` | `"SIGINT"` |
| `ASHA.SHUTDOWN_GRACE_TIMEOUT` | `ASHA.SINK.LIFECYCLE.SHUTDOWN_GRACE_TIMEOUT` | `ASHA_ASHA_SHUTDOWN_GRACE_TIMEOUT` | `--asha-shutdown-grace-timeout` | `5.0` |
| `ASHA.READER_DRAIN_TIMEOUT` | `ASHA.SINK.PROCESS.READER_DRAIN_TIMEOUT` | `ASHA_ASHA_READER_DRAIN_TIMEOUT` | `--asha-reader-drain-timeout` | `8.0` |
| `ASHA.TERMINATE_WAIT` | `ASHA.SINK.TERMINATE.WAIT` | `ASHA_ASHA_TERMINATE_WAIT` | `--asha-terminate-wait` | `1.5` |
| `ASHA.SILENCE_HOLD_SECONDS` | `ASHA.SINK.SILENCE.HOLD_SECONDS` | `ASHA_ASHA_SILENCE_HOLD_SECONDS` | `--asha-silence-hold-seconds` | `30.0` |
| `ASHA.SILENCE_FOREVER` | `ASHA.SINK.SILENCE.FOREVER` | `ASHA_ASHA_SILENCE_FOREVER` | `--asha-silence-forever` | `false` |
| `ASHA.RENDER_DELAY_HOLD` | `ASHA.SINK.RENDER.DELAY.HOLD` | `ASHA_ASHA_RENDER_DELAY_HOLD` | `--asha-render-delay-hold` | `"auto"` |
| `ASHA.RUST_SINK_PRESERVE` | `ASHA.SINK.RUST_SINK_PRESERVE` | `ASHA_ASHA_RUST_SINK_PRESERVE` | `--asha-rust-sink-preserve` | `false` |
| `ASHA.L2CAP_PENDING_BOUND_MS` | `ASHA.SINK.L2CAP.PENDING.BOUND.MS` | `ASHA_ASHA_L2CAP_PENDING_BOUND_MS` | `--asha-l2cap-pending-bound-ms` | `2500` |
| `ASHA_BUILD.LOCK_TIMEOUT` | `ASHA.SINK.BUILD.LOCK_TIMEOUT` | `ASHA_ASHA_BUILD_LOCK_TIMEOUT` | `--asha-build-lock-timeout` | `300.0` |
| `ASHA_BUILD.LOCK_POLL_INTERVAL` | `ASHA.SINK.BUILD.LOCK_POLL_INTERVAL` | `ASHA_ASHA_BUILD_LOCK_POLL_INTERVAL` | `--asha-build-lock-poll-interval` | `0.1` |
| `ASHA_BUILD.CLONE_TIMEOUT` | `ASHA.SINK.BUILD.CLONE_TIMEOUT` | `ASHA_ASHA_BUILD_CLONE_TIMEOUT` | `--asha-build-clone-timeout` | `600.0` |
| `ASHA_BUILD.REVISION_TIMEOUT` | `ASHA.SINK.BUILD.REVISION_TIMEOUT` | `ASHA_ASHA_BUILD_REVISION_TIMEOUT` | `--asha-build-revision-timeout` | `30.0` |
| `ASHA_BUILD.CONFIGURE_TIMEOUT` | `ASHA.SINK.BUILD.CONFIGURE_TIMEOUT` | `ASHA_ASHA_BUILD_CONFIGURE_TIMEOUT` | `--asha-build-configure-timeout` | `300.0` |
| `ASHA_BUILD.BUILD_TIMEOUT` | `ASHA.SINK.BUILD.BUILD_TIMEOUT` | `ASHA_ASHA_BUILD_BUILD_TIMEOUT` | `--asha-build-build-timeout` | `1800.0` |
| `ASHA_BUILD.EXECUTABLE_NAME` | `ASHA.SINK.SOURCE.EXECUTABLE_NAME` | `ASHA_ASHA_BUILD_EXECUTABLE_NAME` | `--asha-build-executable-name` | `"asha_pipewire_sink"` |
| `ASHA_BUILD.BUILD_SUBDIR` | `ASHA.SINK.SOURCE.BUILD_SUBDIR` | `ASHA_ASHA_BUILD_BUILD_SUBDIR` | `--asha-build-build-subdir` | `"build"` |
| `ASHA_BUILD.BUILD_LOCK_FILE` | `ASHA.SINK.BUILD.BUILD_LOCK_FILE` | `ASHA_ASHA_BUILD_BUILD_LOCK_FILE` | `--asha-build-build-lock-file` | `"build.lock"` |
| `ASHA_BUILD.BUILD_LOCK_PERMS` | `ASHA.SINK.BUILD.BUILD_LOCK_PERMS` | `ASHA_ASHA_BUILD_BUILD_LOCK_PERMS` | `--asha-build-build-lock-perms` | `384` |
| `ASHA_BUILD.SOURCE_DIR` | `ASHA.SINK.SOURCE.SOURCE_DIR` | `ASHA_ASHA_BUILD_SOURCE_DIR` | `--asha-build-source-dir` | `"native/asha_pipewire_sink"` |
| `ASHA_BUILD.SOURCE_COMMIT_FILE` | `ASHA.SINK.SOURCE.SOURCE_COMMIT_FILE` | `ASHA_ASHA_BUILD_SOURCE_COMMIT_FILE` | `--asha-build-source-commit-file` | `"VENDORED_COMMIT"` |
| `ASHA_BUILD.INTERNAL_DIR` | `ASHA.SINK.SOURCE.INTERNAL_DIR` | `ASHA_ASHA_BUILD_INTERNAL_DIR` | `--asha-build-internal-dir` | `"~/.local/share/asha_manager/asha_pipewire_sink"` |
| `ASHA_BUILD.GIT_CMD` | `ASHA.SINK.BUILD.GIT_CMD` | `ASHA_ASHA_BUILD_GIT_CMD` | `--asha-build-git-cmd` | `["git", "clone"]` |
| `ASHA_BUILD.GIT_REV_PARSE_CMD` | `ASHA.SINK.BUILD.GIT_REV_PARSE_CMD` | `ASHA_ASHA_BUILD_GIT_REV_PARSE_CMD` | `--asha-build-git-rev-parse-cmd` | `["git", "rev-parse", "HEAD"]` |
| `ASHA_BUILD.CMAKE_CMD` | `ASHA.SINK.BUILD.CMAKE_CMD` | `ASHA_ASHA_BUILD_CMAKE_CMD` | `--asha-build-cmake-cmd` | `["cmake"]` |
| `ASHA_BUILD.MAKE_CMD` | `ASHA.SINK.BUILD.MAKE_CMD` | `ASHA_ASHA_BUILD_MAKE_CMD` | `--asha-build-make-cmd` | `["make"]` |
| `BT.AD_LEGACY_ADVERTISING` | `BLUETOOTH.ADVERTISEMENT.AD_LEGACY_ADVERTISING` | `ASHA_BT_AD_LEGACY_ADVERTISING` | `--bt-ad-legacy-advertising` | `true` |
| `BT.AD_INTERFACE_WAIT_TIMEOUT` | `BLUETOOTH.ADVERTISEMENT.AD_INTERFACE_WAIT_TIMEOUT` | `ASHA_BT_AD_INTERFACE_WAIT_TIMEOUT` | `--bt-ad-interface-wait-timeout` | `5.0` |
| `BT.USE_DBUS` | `BLUETOOTH.DBUS.USE_DBUS` | `ASHA_BT_USE_DBUS` | `--bt-use-dbus` | `false` |
| `BT.PAIR_BEFORE_CONNECT` | `BLUETOOTH.PAIRING.HOUSEKEEPING.PAIR_BEFORE_CONNECT` | `ASHA_BT_PAIR_BEFORE_CONNECT` | `--bt-pair-before-connect` | `false` |
| `BT.INIT_POLL_INTERVAL` | `BLUETOOTH.ADAPTER.POWER.INIT_POLL_INTERVAL` | `ASHA_BT_INIT_POLL_INTERVAL` | `--bt-init-poll-interval` | `1.0` |
| `BT.INIT_POWERED_TIMEOUT` | `BLUETOOTH.ADAPTER.POWER.INIT_POWERED_TIMEOUT` | `ASHA_BT_INIT_POWERED_TIMEOUT` | `--bt-init-powered-timeout` | `30.0` |
| `BT.DISABLE_DISCOVERABLE_MODE` | `BLUETOOTH.PAIRING.HOUSEKEEPING.DISABLE_DISCOVERABLE_MODE` | `ASHA_BT_DISABLE_DISCOVERABLE_MODE` | `--bt-disable-discoverable-mode` | `"all"` |
| `BT.POWERED_ON_MARKER` | `BLUETOOTH.ADAPTER.POWER.POWERED_ON_MARKER` | `ASHA_BT_POWERED_ON_MARKER` | `--bt-powered-on-marker` | `"Powered: yes"` |
| `BT.INIT_COMMANDS` | `BLUETOOTH.ADAPTER.POWER.INIT_COMMANDS` | `ASHA_BT_INIT_COMMANDS` | `--bt-init-commands` | `[["rfkill", "unblock", "bluetooth"], ["bluetoothctl", "power", "on"]]` |
| `BT.PAIR_INIT_COMMANDS` | `BLUETOOTH.PAIRING.AGENT.PAIR_INIT_COMMANDS` | `ASHA_BT_PAIR_INIT_COMMANDS` | `--bt-pair-init-commands` | `[["bluetoothctl", "discoverable", "on"], ["bluetoothctl", "agent", "KeyboardDisplay"]]` |
| `BT.NORMAL_AGENT_CMD` | `BLUETOOTH.PAIRING.AGENT.NORMAL_AGENT_CMD` | `ASHA_BT_NORMAL_AGENT_CMD` | `--bt-normal-agent-cmd` | `["bluetoothctl", "agent", "on"]` |
| `BT.PAIRABLE_ON_CMD` | `BLUETOOTH.PAIRING.AGENT.PAIRABLE_ON_CMD` | `ASHA_BT_PAIRABLE_ON_CMD` | `--bt-pairable-on-cmd` | `["bluetoothctl", "pairable", "on"]` |
| `BT.ADAPTER_PATH` | `BLUETOOTH.ADAPTER.PATH.ADAPTER_PATH` | `ASHA_BT_ADAPTER_PATH` | `--bt-adapter-path` | `"/org/bluez/hci0"` |
| `BT.AD_MANAGER_IFACE` | `BLUETOOTH.ADVERTISEMENT.AD_MANAGER_IFACE` | `ASHA_BT_AD_MANAGER_IFACE` | `--bt-ad-manager-iface` | `"org.bluez.LEAdvertisingManager1"` |
| `BT.AD_TYPE` | `BLUETOOTH.ADVERTISEMENT.AD_TYPE` | `ASHA_BT_AD_TYPE` | `--bt-ad-type` | `"peripheral"` |
| `BT.AD_LOCAL_NAME` | `BLUETOOTH.ADVERTISEMENT.AD_LOCAL_NAME` | `ASHA_BT_AD_LOCAL_NAME` | `--bt-ad-local-name` | `"ASHA Stream"` |
| `BT.AD_INCLUDES` | `BLUETOOTH.ADVERTISEMENT.AD_INCLUDES` | `ASHA_BT_AD_INCLUDES` | `--bt-ad-includes` | `["tx-power"]` |
| `BT.AD_PATH_BASE` | `BLUETOOTH.ADVERTISEMENT.AD_PATH_BASE` | `ASHA_BT_AD_PATH_BASE` | `--bt-ad-path-base` | `"/org/bluez/example/advertisement"` |
| `BT.REMOVE_CMD` | `BLUETOOTH.CONNECTION.REMOVAL.REMOVE_CMD` | `ASHA_BT_REMOVE_CMD` | `--bt-remove-cmd` | `"remove"` |
| `BT.DISCONNECT_CMD` | `BLUETOOTH.CONNECTION.REMOVAL.DISCONNECT_CMD` | `ASHA_BT_DISCONNECT_CMD` | `--bt-disconnect-cmd` | `"disconnect"` |
| `BT.AGENT_OFF_CMD` | `BLUETOOTH.PAIRING.AGENT.AGENT_OFF_CMD` | `ASHA_BT_AGENT_OFF_CMD` | `--bt-agent-off-cmd` | `["bluetoothctl", "agent", "off"]` |
| `BT.POWER_OFF_CMD` | `BLUETOOTH.ADAPTER.POWER.POWER_OFF_CMD` | `ASHA_BT_POWER_OFF_CMD` | `--bt-power-off-cmd` | `["bluetoothctl", "power", "off"]` |
| `BT.PAIRABLE_OFF_CMD` | `BLUETOOTH.PAIRING.AGENT.PAIRABLE_OFF_CMD` | `ASHA_BT_PAIRABLE_OFF_CMD` | `--bt-pairable-off-cmd` | `["bluetoothctl", "pairable", "off"]` |
| `BT.VERIFY_CONNECTED_CMD` | `BLUETOOTH.CONNECTION.MONITOR.VERIFY_CONNECTED_CMD` | `ASHA_BT_VERIFY_CONNECTED_CMD` | `--bt-verify-connected-cmd` | `"info"` |
| `BT.SHOW_CMD` | `BLUETOOTH.ADAPTER.POWER.SHOW_CMD` | `ASHA_BT_SHOW_CMD` | `--bt-show-cmd` | `"show"` |
| `BT.CONNECTED_MARKER` | `BLUETOOTH.CONNECTION.MONITOR.CONNECTED_MARKER` | `ASHA_BT_CONNECTED_MARKER` | `--bt-connected-marker` | `"Connected: yes"` |
| `BT.CONNECTED_NOT_MARKER` | `BLUETOOTH.CONNECTION.MONITOR.CONNECTED_NOT_MARKER` | `ASHA_BT_CONNECTED_NOT_MARKER` | `--bt-connected-not-marker` | `"Connected: no"` |
| `BT.AD_THREAD_JOIN_TIMEOUT` | `BLUETOOTH.ADVERTISEMENT.AD_THREAD_JOIN_TIMEOUT` | `ASHA_BT_AD_THREAD_JOIN_TIMEOUT` | `--bt-ad-thread-join-timeout` | `2.0` |
| `BT.RSSI_PAIRED` | `BLUETOOTH.DEVICE.RSSI.PAIRED` | `ASHA_BT_RSSI_PAIRED` | `--bt-rssi-paired` | `-127` |
| `BT.RSSI_UNPAIRED` | `BLUETOOTH.DEVICE.RSSI.UNPAIRED` | `ASHA_BT_RSSI_UNPAIRED` | `--bt-rssi-unpaired` | `-127` |
| `BT.RPA_FRESHNESS_S` | `BLUETOOTH.DEVICE.RPA_FRESHNESS_S` | `ASHA_BT_RPA_FRESHNESS_S` | `--bt-rpa-freshness-s` | `300` |
| `SCAN.ENCODING` | `BLUETOOTH.DISCOVERY.SCAN.ENCODING` | `ASHA_SCAN_ENCODING` | `--scan-encoding` | `"utf-8"` |
| `SCAN.DECODE_ERRORS` | `BLUETOOTH.DISCOVERY.SCAN.DECODE_ERRORS` | `ASHA_SCAN_DECODE_ERRORS` | `--scan-decode-errors` | `"ignore"` |
| `SCAN.LINE_DELIM` | `BLUETOOTH.DISCOVERY.SCAN.LINE_DELIM` | `ASHA_SCAN_LINE_DELIM` | `--scan-line-delim` | `"\n"` |
| `SCAN.MAX_LINE_CHARS` | `BLUETOOTH.DISCOVERY.SCAN.MAX_LINE_CHARS` | `ASHA_SCAN_MAX_LINE_CHARS` | `--scan-max-line-chars` | `0` |
| `SCAN.RESTART_DELAY` | `BLUETOOTH.DISCOVERY.SCAN.RESTART_DELAY` | `ASHA_SCAN_RESTART_DELAY` | `--scan-restart-delay` | `1.0` |
| `SCAN.ON_CMD` | `BLUETOOTH.DISCOVERY.SCAN.COMMAND` | `ASHA_SCAN_ON_CMD` | `--scan-on-cmd` | `"scan on"` |
| `SCAN.COMMAND` | `BLUETOOTH.DISCOVERY.SCAN.COMMAND` | `ASHA_SCAN_COMMAND` | `--scan-command` | `"scan on"` |
| `SCAN.DBUS_POLL_INTERVAL` | `BLUETOOTH.DISCOVERY.SCAN.DBUS_POLL_INTERVAL` | `ASHA_SCAN_DBUS_POLL_INTERVAL` | `--scan-dbus-poll-interval` | `2.0` |
| `SCAN.POLL_INTERVAL` | `BLUETOOTH.DISCOVERY.SCAN.POLL_INTERVAL` | `ASHA_SCAN_POLL_INTERVAL` | `--scan-poll-interval` | `2.0` |
| `SCAN.WRAPPER_CMD` | `BLUETOOTH.DISCOVERY.SCAN.WRAPPER_CMD` | `ASHA_SCAN_WRAPPER_CMD` | `--scan-wrapper-cmd` | `["stdbuf", "-oL"]` |
| `SCAN.RECONCILE_INTERVAL` | `BLUETOOTH.SCAN.RECONCILE_INTERVAL` | `ASHA_SCAN_RECONCILE_INTERVAL` | `--scan-reconcile_interval` | `30.0` |
| `MONITOR.LOSS_CONFIRMATION_CHECKS` | `BLUETOOTH.CONNECTION.MONITOR.LOSS_CONFIRMATION_CHECKS` | `ASHA_MONITOR_LOSS_CONFIRMATION_CHECKS` | `--monitor-loss-confirmation-checks` | `2` |
| `MONITOR.ACTIVE_SLEEP` | `BLUETOOTH.CONNECTION.MONITOR.ACTIVE_SLEEP` | `ASHA_MONITOR_ACTIVE_SLEEP` | `--monitor-active-sleep` | `10.0` |
| `MONITOR.IDLE_SLEEP` | `BLUETOOTH.CONNECTION.MONITOR.IDLE_SLEEP` | `ASHA_MONITOR_IDLE_SLEEP` | `--monitor-idle-sleep` | `1.0` |
| `MONITOR.CHECK_TTL` | `BLUETOOTH.CONNECTION.MONITOR.CHECK_TTL` | `ASHA_MONITOR_CHECK_TTL` | `--monitor-check-ttl` | `5.0` |
| `MONITOR.JOIN_TIMEOUT` | `BLUETOOTH.CONNECTION.MONITOR.JOIN_TIMEOUT` | `ASHA_MONITOR_JOIN_TIMEOUT` | `--monitor-join-timeout` | `5.0` |
| `MONITOR.ENABLED` | `BLUETOOTH.CONNECTION.MONITOR.ENABLED` | `ASHA_MONITOR_ENABLED` | `--monitor-enabled` | `false` |
| `GATT.ALLOW` | `BLUETOOTH.GATT.TRIGGER.ALLOW` | `ASHA_GATT_ALLOW` | `--gatt-allow` | `true` |
| `GATT.VOLUME_ID` | `BLUETOOTH.GATT.CHARACTERISTIC.VOLUME_ID` | `ASHA_GATT_VOLUME_ID` | `--gatt-volume-id` | `"00e4ca9e-ab14-41e4-8823-f9e70c7e91df"` |
| `GATT.VOLUME_VALUE` | `ASHA.VOLUME.GATT.VOLUME_VALUE` | `ASHA_GATT_VOLUME_VALUE` | `--gatt-volume-value` | `"0xff"` |
| `GATT.VOLUME_SEC_ID` | `BLUETOOTH.GATT.CHARACTERISTIC.VOLUME_SEC_ID` | `ASHA_GATT_VOLUME_SEC_ID` | `--gatt-volume-sec-id` | `"00e4ca9e-ab14-41e4-8823-f9e70c7e91df"` |
| `GATT.VOLUME_SEC_VALUE` | `ASHA.VOLUME.GATT.VOLUME_SEC_VALUE` | `ASHA_GATT_VOLUME_SEC_VALUE` | `--gatt-volume-sec-value` | `"0xff"` |
| `GATT.TRIGGER_MODE` | `BLUETOOTH.GATT.TRIGGER.TRIGGER_MODE` | `ASHA_GATT_TRIGGER_MODE` | `--gatt-trigger-mode` | `"increment"` |
| `GATT.TRIGGER_DURATION` | `BLUETOOTH.GATT.TRIGGER.TRIGGER_DURATION` | `ASHA_GATT_TRIGGER_DURATION` | `--gatt-trigger-duration` | `0.3` |
| `GATT.FREQUENCY_INT` | `BLUETOOTH.GATT.TRIGGER.FREQUENCY_INT` | `ASHA_GATT_FREQUENCY_INT` | `--gatt-frequency-int` | `3` |
| `GATT.PER_DEVICE_VOLUME` | `ASHA.VOLUME.GATT.PER_DEVICE_VOLUME` | `ASHA_GATT_PER_DEVICE_VOLUME` | `--gatt-per-device-volume` | `true` |
| `GATT.MAX_CONCURRENT` | `BLUETOOTH.GATT.WRITE.MAX_CONCURRENT` | `ASHA_GATT_MAX_CONCURRENT` | `--gatt-max-concurrent` | `3` |
| `GATT.BATCH_TIMEOUT` | `BLUETOOTH.GATT.WRITE.BATCH_TIMEOUT` | `ASHA_GATT_BATCH_TIMEOUT` | `--gatt-batch-timeout` | `15.0` |
| `GATT.BATCH_PER_CALL_TIMEOUT` | `BLUETOOTH.GATT.WRITE.BATCH_PER_CALL_TIMEOUT` | `ASHA_GATT_BATCH_PER_CALL_TIMEOUT` | `--gatt-batch-per-call-timeout` | `"random:2.0,4.0"` |
| `GATT.BLUETOOTHCTL_TIMEOUT` | `BLUETOOTH.GATT.WRITE.BLUETOOTHCTL_TIMEOUT` | `ASHA_GATT_BLUETOOTHCTL_TIMEOUT` | `--gatt-bluetoothctl-timeout` | `10.0` |
| `GATT.FAIL_MARKERS` | `BLUETOOTH.GATT.WRITE.FAIL_MARKERS` | `ASHA_GATT_FAIL_MARKERS` | `--gatt-fail-markers` | `["failed to write", "not connected", "unable to connect", "failed to connect", "connection refused", "operation failed"]` |
| `GATT.FAIL_LOG_EXCERPT_CHARS` | `BLUETOOTH.GATT.WRITE.FAIL_LOG_EXCERPT_CHARS` | `ASHA_GATT_FAIL_LOG_EXCERPT_CHARS` | `--gatt-fail-log-excerpt-chars` | `300` |
| `GATT.SCRIPT_TEMPLATE` | `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.SCRIPT_TEMPLATE` | `ASHA_GATT_SCRIPT_TEMPLATE` | `--gatt-script-template` | `"connect %s\ngatt.select-attribute %s\ngatt.write %s\nexit\n"` |
| `GATT.MIC_VOLUME_SEC_ID` | `BLUETOOTH.GATT.MIC_VOLUME_SEC_ID` | `ASHA_GATT_MIC_VOLUME_SEC_ID` | `--gatt-mic-volume-sec-id` | `"f3f594f9-e210-48f3-85e2-4b0cf235a9d3"` |
| `GATT.MIC_VOLUME_ID` | `BLUETOOTH.GATT.MIC_VOLUME_ID` | `ASHA_GATT_MIC_VOLUME_ID` | `--gatt-mic-volume-id` | `"f3f594f9-e210-48f3-85e2-4b0cf235a9d3"` |
| `ASHA_CONTROL.ENABLED` | `ASHA.STREAM.CONTROL.ENABLED` | `ASHA_ASHA_CONTROL_ENABLED` | `--asha-control-enabled` | `false` |
| `ASHA_CONTROL.START_DISPATCH_ENABLED` | `ASHA.STREAM.CONTROL.START_DISPATCH_ENABLED` | `ASHA_ASHA_CONTROL_START_DISPATCH_ENABLED` | `--asha-control-start-dispatch-enabled` | `true` |
| `ASHA_CONTROL.STOP_DISPATCH_ENABLED` | `ASHA.STREAM.CONTROL.STOP_DISPATCH_ENABLED` | `ASHA_ASHA_CONTROL_STOP_DISPATCH_ENABLED` | `--asha-control-stop-dispatch-enabled` | `true` |
| `ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS` | `ASHA.STREAM.CONTROL.STOP_MIN_PAUSE_SECONDS` | `ASHA_ASHA_CONTROL_STOP_MIN_PAUSE_SECONDS` | `--asha-control-stop-min-pause-seconds` | `30.0` |
| `ASHA_CONTROL.STOP_FLAG_REARM` | `ASHA.STREAM.CONTROL.STOP_FLAG_REARM` | `ASHA_ASHA_CONTROL_STOP_FLAG_REARM` | `--asha-control-stop-flag-rearm` | `"per-pause-episode"` |
| `ASHA_CONTROL.RESTART_AFTER_STOP` | `ASHA.STREAM.CONTROL.RECOVERY.RESTART_AFTER_STOP` | `ASHA_ASHA_CONTROL_RESTART_AFTER_STOP` | `--asha-control-restart-after-stop` | `false` |
| `ASHA_CONTROL.RESTART_ON_STREAMING_TO_PAUSED` | `ASHA.STREAM.CONTROL.RECOVERY.RESTART_ON_STREAMING_TO_PAUSED` | `ASHA_ASHA_CONTROL_RESTART_ON_STREAMING_TO_PAUSED` | `--asha-control-restart-on-streaming-to-paused` | `false` |
| `ASHA_CONTROL.CONTROL_ID` | `ASHA.STREAM.CONTROL.CONTROL_ID` | `ASHA_ASHA_CONTROL_CONTROL_ID` | `--asha-control-control-id` | `"f0d4de7e-4a88-476c-9d9f-1937b0996cc0"` |
| `ASHA_CONTROL.AUDIO_STATUS_ID` | `ASHA.STREAM.CONTROL.AUDIO_STATUS_ID` | `ASHA_ASHA_CONTROL_AUDIO_STATUS_ID` | `--asha-control-audio-status-id` | `"38663f1a-e711-4cac-b641-326b56404837"` |
| `ASHA_CONTROL.OPCODE_START` | `ASHA.STREAM.CONTROL.OPCODE_START` | `ASHA_ASHA_CONTROL_OPCODE_START` | `--asha-control-opcode-start` | `1` |
| `ASHA_CONTROL.OPCODE_STOP` | `ASHA.STREAM.CONTROL.OPCODE_STOP` | `ASHA_ASHA_CONTROL_OPCODE_STOP` | `--asha-control-opcode-stop` | `2` |
| `ASHA_CONTROL.VOLUME_BASE` | `ASHA.VOLUME.START_PAYLOAD.VOLUME_BASE` | `ASHA_ASHA_CONTROL_VOLUME_BASE` | `--asha-control-volume-base` | `16` |
| `ASHA_CONTROL.CODEC` | `ASHA.STREAM.CONTROL.CODEC` | `ASHA_ASHA_CONTROL_CODEC` | `--asha-control-codec` | `1` |
| `ASHA_CONTROL.AUDIO_TYPE` | `ASHA.STREAM.CONTROL.AUDIO_TYPE` | `ASHA_ASHA_CONTROL_AUDIO_TYPE` | `--asha-control-audio-type` | `3` |
| `ASHA_CONTROL.VOLUME` | `ASHA.VOLUME.START_PAYLOAD.VOLUME` | `ASHA_ASHA_CONTROL_VOLUME` | `--asha-control-volume` | `"0x00"` |
| `ASHA_CONTROL.OTHER_STATE` | `ASHA.STREAM.CONTROL.OTHER_STATE` | `ASHA_ASHA_CONTROL_OTHER_STATE` | `--asha-control-other-state` | `"auto"` |
| `ASHA_CONTROL.WRITE_TIMEOUT` | `ASHA.STREAM.CONTROL.WRITE_TIMEOUT` | `ASHA_ASHA_CONTROL_WRITE_TIMEOUT` | `--asha-control-write-timeout` | `10.0` |
| `ASHA_CONTROL.RETRIGGER_AFTER_RECONNECT` | `ASHA.STREAM.CONTROL.RETRIGGER_AFTER_RECONNECT` | `ASHA_ASHA_CONTROL_RETRIGGER_AFTER_RECONNECT` | `--asha-control-retrigger-after-reconnect` | `false` |
| `ASHA_CONTROL.REPORT_STATE_EVENTS` | `ASHA.STREAM.CONTROL.REPORT_STATE_EVENTS` | `ASHA_ASHA_CONTROL_REPORT_STATE_EVENTS` | `--asha-control-report-state-events` | `true` |
| `ASHA_CONTROL.WORKER_JOIN_TIMEOUT` | `ASHA.STREAM.CONTROL.WORKER_JOIN_TIMEOUT` | `ASHA_ASHA_CONTROL_WORKER_JOIN_TIMEOUT` | `--asha-control-worker-join-timeout` | `5.0` |
| `FORWARDING_HOLD.ENABLED` | `ASHA.FORWARDING.HOLD.ENABLED` | `ASHA_FORWARDING_HOLD_ENABLED` | `--forwarding-hold-enabled` | `false` |
| `FORWARDING_HOLD.SOCKET_PATH` | `ASHA.FORWARDING.HOLD.SOCKET_PATH` | `ASHA_FORWARDING_HOLD_SOCKET_PATH` | `--forwarding-hold-socket-path` | `""` |
| `FORWARDING_HOLD.REQUEST_TIMEOUT` | `ASHA.FORWARDING.HOLD.REQUEST_TIMEOUT` | `ASHA_FORWARDING_HOLD_REQUEST_TIMEOUT` | `--forwarding-hold-request-timeout` | `5.0` |
| `FORWARDING_HOLD.ON_HOLD_FAILURE` | `ASHA.FORWARDING.HOLD.ON_HOLD_FAILURE` | `ASHA_FORWARDING_HOLD_ON_HOLD_FAILURE` | `--forwarding-hold-on-hold-failure` | `"abort"` |
| `FORWARDING_HOLD.ENGAGE` | `ASHA.FORWARDING.HOLD.ENGAGE` | `ASHA_FORWARDING_HOLD_ENGAGE` | `--forwarding-hold-engage` | `"recovery"` |
| `FORWARDING_HOLD.RELEASE_ON_SHUTDOWN` | `ASHA.FORWARDING.HOLD.RELEASE_ON_SHUTDOWN` | `ASHA_FORWARDING_HOLD_RELEASE_ON_SHUTDOWN` | `--forwarding-hold-release-on-shutdown` | `true` |
| `FORWARDING_HOLD.RECONNECT_COOLDOWN` | `ASHA.FORWARDING.HOLD.RECONNECT_COOLDOWN` | `ASHA_FORWARDING_HOLD_RECONNECT_COOLDOWN` | `--forwarding-hold-reconnect-cooldown` | `2.0` |
| `FORWARDING_HOLD.WORKER_JOIN_TIMEOUT` | `ASHA.FORWARDING.HOLD.WORKER_JOIN_TIMEOUT` | `ASHA_FORWARDING_HOLD_WORKER_JOIN_TIMEOUT` | `--forwarding-hold-worker-join-timeout` | `3.0` |
| `FORWARDING_HOLD.RESTART_VIA` | `ASHA.FORWARDING.HOLD.RESTART_VIA` | `ASHA_FORWARDING_HOLD_RESTART_VIA` | `--forwarding-hold-restart-via` | `"auto"` |
| `FORWARDING_HOLD.READY_MODE` | `ASHA.STREAM.READINESS.READY_MODE` | `ASHA_FORWARDING_HOLD_READY_MODE` | `--forwarding-hold-ready-mode` | `"events"` |
| `FORWARDING_HOLD.READY_TIMEOUT` | `ASHA.STREAM.READINESS.READY_TIMEOUT` | `ASHA_FORWARDING_HOLD_READY_TIMEOUT` | `--forwarding-hold-ready-timeout` | `20.0` |
| `FORWARDING_HOLD.READY_POLL_INTERVAL` | `ASHA.STREAM.READINESS.READY_POLL_INTERVAL` | `ASHA_FORWARDING_HOLD_READY_POLL_INTERVAL` | `--forwarding-hold-ready-poll-interval` | `0.25` |
| `FORWARDING_HOLD.AUTO_RECOVER` | `ASHA.FORWARDING.RECOVERY.AUTO_RECOVER` | `ASHA_FORWARDING_HOLD_AUTO_RECOVER` | `--forwarding-hold-auto-recover` | `false` |
| `FORWARDING_HOLD.AUTO_RECOVER_DELAY` | `ASHA.FORWARDING.RECOVERY.AUTO_RECOVER_DELAY` | `ASHA_FORWARDING_HOLD_AUTO_RECOVER_DELAY` | `--forwarding-hold-auto-recover-delay` | `3.0` |
| `FORWARDING_HOLD.AUTO_RECOVER_MAX_ATTEMPTS` | `ASHA.FORWARDING.RECOVERY.AUTO_RECOVER_MAX_ATTEMPTS` | `ASHA_FORWARDING_HOLD_AUTO_RECOVER_MAX_ATTEMPTS` | `--forwarding-hold-auto-recover-max-attempts` | `3` |
| `RETRY.VOLUME_ENABLED` | `BLUETOOTH.GATT.RETRY.VOLUME_ENABLED` | `ASHA_RETRY_VOLUME_ENABLED` | `--retry-volume-enabled` | `false` |
| `RETRY.VOLUME_MAX_RETRIES` | `BLUETOOTH.GATT.RETRY.VOLUME_MAX_RETRIES` | `ASHA_RETRY_VOLUME_MAX_RETRIES` | `--retry-volume-max-retries` | `0` |
| `RETRY.VOLUME_UNLIMITED` | `BLUETOOTH.GATT.RETRY.VOLUME_UNLIMITED` | `ASHA_RETRY_VOLUME_UNLIMITED` | `--retry-volume-unlimited` | `false` |
| `RETRY.VOLUME_DELAY_S` | `BLUETOOTH.GATT.RETRY.VOLUME_DELAY_S` | `ASHA_RETRY_VOLUME_DELAY_S` | `--retry-volume-delay-s` | `0.5` |
| `RETRY.VOLUME_ON_UNCERTAIN` | `BLUETOOTH.GATT.RETRY.VOLUME_ON_UNCERTAIN` | `ASHA_RETRY_VOLUME_ON_UNCERTAIN` | `--retry-volume-on-uncertain` | `"never"` |
| `RETRY.START_ENABLED` | `ASHA.STREAM.RECOVERY.START_ENABLED` | `ASHA_RETRY_START_ENABLED` | `--retry-start-enabled` | `true` |
| `RETRY.START_MAX_RETRIES` | `ASHA.STREAM.RECOVERY.START_MAX_RETRIES` | `ASHA_RETRY_START_MAX_RETRIES` | `--retry-start-max-retries` | `3` |
| `RETRY.START_UNLIMITED` | `ASHA.STREAM.RECOVERY.START_UNLIMITED` | `ASHA_RETRY_START_UNLIMITED` | `--retry-start-unlimited` | `false` |
| `RETRY.START_DELAY_S` | `ASHA.STREAM.RECOVERY.START_DELAY_S` | `ASHA_RETRY_START_DELAY_S` | `--retry-start-delay-s` | `0.5` |
| `RETRY.START_ON_UNCERTAIN` | `ASHA.STREAM.RECOVERY.START_ON_UNCERTAIN` | `ASHA_RETRY_START_ON_UNCERTAIN` | `--retry-start-on-uncertain` | `"never"` |
| `RETRY.STOP_ENABLED` | `ASHA.STREAM.RECOVERY.STOP_ENABLED` | `ASHA_RETRY_STOP_ENABLED` | `--retry-stop-enabled` | `true` |
| `RETRY.STOP_MAX_RETRIES` | `ASHA.STREAM.RECOVERY.STOP_MAX_RETRIES` | `ASHA_RETRY_STOP_MAX_RETRIES` | `--retry-stop-max-retries` | `3` |
| `RETRY.STOP_UNLIMITED` | `ASHA.STREAM.RECOVERY.STOP_UNLIMITED` | `ASHA_RETRY_STOP_UNLIMITED` | `--retry-stop-unlimited` | `false` |
| `RETRY.STOP_DELAY_S` | `ASHA.STREAM.RECOVERY.STOP_DELAY_S` | `ASHA_RETRY_STOP_DELAY_S` | `--retry-stop-delay-s` | `0.5` |
| `RETRY.STOP_ON_UNCERTAIN` | `ASHA.STREAM.RECOVERY.STOP_ON_UNCERTAIN` | `ASHA_RETRY_STOP_ON_UNCERTAIN` | `--retry-stop-on-uncertain` | `"never"` |
| `REMOVAL.ON_EXIT` | `BLUETOOTH.CONNECTION.REMOVAL.ON_EXIT` | `ASHA_REMOVAL_ON_EXIT` | `--removal-on-exit` | `false` |
| `REMOVAL.ON_ASHA_FAILURE` | `BLUETOOTH.CONNECTION.REMOVAL.ON_ASHA_FAILURE` | `ASHA_REMOVAL_ON_ASHA_FAILURE` | `--removal-on-asha-failure` | `false` |
| `REMOVAL.ON_CONNECT_FAILURE` | `BLUETOOTH.CONNECTION.REMOVAL.ON_CONNECT_FAILURE` | `ASHA_REMOVAL_ON_CONNECT_FAILURE` | `--removal-on-connect-failure` | `false` |
| `REMOVAL.ON_RETRY_EXHAUSTED` | `BLUETOOTH.CONNECTION.REMOVAL.ON_RETRY_EXHAUSTED` | `ASHA_REMOVAL_ON_RETRY_EXHAUSTED` | `--removal-on-retry-exhausted` | `false` |
| `REMOVAL.ON_UNEXPECTED_DISCONNECT` | `BLUETOOTH.CONNECTION.REMOVAL.ON_UNEXPECTED_DISCONNECT` | `ASHA_REMOVAL_ON_UNEXPECTED_DISCONNECT` | `--removal-on-unexpected-disconnect` | `false` |
| `BT_CACHE.FETCH_WAIT_TIMEOUT` | `BLUETOOTH.DISCOVERY.ENUMERATION.FETCH_WAIT_TIMEOUT` | `ASHA_BT_CACHE_FETCH_WAIT_TIMEOUT` | `--bt-cache-fetch-wait-timeout` | `10.0` |
| `BT_CACHE.DEVICES_COMMAND` | `BLUETOOTH.DISCOVERY.ENUMERATION.DEVICES_COMMAND` | `ASHA_BT_CACHE_DEVICES_COMMAND` | `--bt-cache-devices-command` | `"devices"` |
| `BT_CACHE.TTL` | `BLUETOOTH.DISCOVERY.ENUMERATION.TTL` | `ASHA_BT_CACHE_TTL` | `--bt-cache-ttl` | `5.0` |
| `BT_CACHE.NEGATIVE_TTL` | `BLUETOOTH.DISCOVERY.ENUMERATION.NEGATIVE_TTL` | `ASHA_BT_CACHE_NEGATIVE_TTL` | `--bt-cache-negative-ttl` | `2.0` |
| `PERSIST.VOLUMES_ENABLED` | `PERSISTENCE.SAVE.VOLUMES_ENABLED` | `ASHA_PERSIST_VOLUMES_ENABLED` | `--persist-volumes-enabled` | `true` |
| `PERSIST.LATENCIES_ENABLED` | `PERSISTENCE.SAVE.LATENCIES_ENABLED` | `ASHA_PERSIST_LATENCIES_ENABLED` | `--persist-latencies-enabled` | `true` |
| `PERSIST.CONFIG_LOCK` | `PERSISTENCE.SAVE.CONFIG_LOCK` | `ASHA_PERSIST_CONFIG_LOCK` | `--persist-config-lock` | `true` |
| `MANUAL_PAIR.INITIAL_DELAY` | `BLUETOOTH.PAIRING.MANUAL.INITIAL_DELAY` | `ASHA_MANUAL_PAIR_INITIAL_DELAY` | `--manual-pair-initial-delay` | `3.54` |
| `MANUAL_PAIR.LOCK_POLL_INTERVAL` | `BLUETOOTH.PAIRING.MANUAL.LOCK_POLL_INTERVAL` | `ASHA_MANUAL_PAIR_LOCK_POLL_INTERVAL` | `--manual-pair-lock-poll-interval` | `0.1` |
| `STARTUP.COMMAND_TIMEOUT` | `BLUETOOTH.ADAPTER.POWER.COMMAND_TIMEOUT` | `ASHA_STARTUP_COMMAND_TIMEOUT` | `--startup-command-timeout` | `30.0` |
| `STARTUP.PROPERTY_CALL_TIMEOUT` | `BLUETOOTH.ADAPTER.POWER.PROPERTY_CALL_TIMEOUT` | `ASHA_STARTUP_PROPERTY_CALL_TIMEOUT` | `--startup-property-call-timeout` | `2.0` |
| `STARTUP.RFKILL_SYSFS_DIR` | `BLUETOOTH.ADAPTER.POWER.RFKILL_SYSFS_DIR` | `ASHA_STARTUP_RFKILL_SYSFS_DIR` | `--startup-rfkill-sysfs-dir` | `"/sys/class/rfkill"` |
| `STARTUP.SERVICE_STATUS_CMD` | `BLUETOOTH.ADAPTER.POWER.SERVICE_STATUS_CMD` | `ASHA_STARTUP_SERVICE_STATUS_CMD` | `--startup-service-status-cmd` | `["systemctl", "is-active", "bluetooth.service"]` |
| `STARTUP.SERVICE_START_CMD` | `BLUETOOTH.ADAPTER.POWER.SERVICE_START_CMD` | `ASHA_STARTUP_SERVICE_START_CMD` | `--startup-service-start-cmd` | `["systemctl", "--no-ask-password", "start", "bluetooth.service"]` |
| `STARTUP.RFKILL_UNBLOCK_CMD` | `BLUETOOTH.ADAPTER.POWER.RFKILL_UNBLOCK_CMD` | `ASHA_STARTUP_RFKILL_UNBLOCK_CMD` | `--startup-rfkill-unblock-cmd` | `["rfkill", "unblock", "bluetooth"]` |
| `STARTUP.HELPER_LOCALE` | `BLUETOOTH.ADAPTER.POWER.HELPER_LOCALE` | `ASHA_STARTUP_HELPER_LOCALE` | `--startup-helper-locale` | `"C"` |
| `STARTUP.PERMISSION_ERROR_MARKERS` | `BLUETOOTH.ADAPTER.POWER.PERMISSION_ERROR_MARKERS` | `ASHA_STARTUP_PERMISSION_ERROR_MARKERS` | `--startup-permission-error-markers` | `["permission denied", "operation not permitted", "access denied", "interactive authentication required", "authentication is required", "not authorized", "not permitted"]` |
| `STARTUP.SERVICE_ACTIVE_STATES` | `BLUETOOTH.ADAPTER.POWER.SERVICE_ACTIVE_STATES` | `ASHA_STARTUP_SERVICE_ACTIVE_STATES` | `--startup-service-active-states` | `["active"]` |
| `STARTUP.SERVICE_TRANSITION_STATES` | `BLUETOOTH.ADAPTER.POWER.SERVICE_TRANSITION_STATES` | `ASHA_STARTUP_SERVICE_TRANSITION_STATES` | `--startup-service-transition-states` | `["activating", "reloading"]` |
| `STARTUP.SERVICE_STARTABLE_STATES` | `BLUETOOTH.ADAPTER.POWER.SERVICE_STARTABLE_STATES` | `ASHA_STARTUP_SERVICE_STARTABLE_STATES` | `--startup-service-startable-states` | `["inactive", "failed"]` |
| `STARTUP.SERVICE_STARTABLE_EXIT_CODES` | `BLUETOOTH.ADAPTER.POWER.SERVICE_STARTABLE_EXIT_CODES` | `ASHA_STARTUP_SERVICE_STARTABLE_EXIT_CODES` | `--startup-service-startable-exit-codes` | `[0, 3]` |
| `DBUS.TRACE` | `BLUETOOTH.DBUS.TRACE` | `ASHA_DBUS_TRACE` | `--dbus-trace` | `""` |
| `DBUS.ADDRESS_PARSE_WINDOW` | `BLUETOOTH.DBUS.ADDRESS_PARSE_WINDOW` | `ASHA_DBUS_ADDRESS_PARSE_WINDOW` | `--dbus-address-parse-window` | `200` |
| `DBUS.PATH_LOG_DEVICE_LIMIT` | `BLUETOOTH.DBUS.PATH_LOG_DEVICE_LIMIT` | `ASHA_DBUS_PATH_LOG_DEVICE_LIMIT` | `--dbus-path-log-device-limit` | `6` |
| `DBUS.CONNECT_PROXY_MARGIN` | `BLUETOOTH.DBUS.CONNECT_PROXY_MARGIN` | `ASHA_DBUS_CONNECT_PROXY_MARGIN` | `--dbus-connect-proxy-margin` | `5.0` |
| `DBUS.PAIR_PROXY_MARGIN` | `BLUETOOTH.PAIRING.HOUSEKEEPING.PAIR_PROXY_MARGIN` | `ASHA_DBUS_PAIR_PROXY_MARGIN` | `--dbus-pair-proxy-margin` | `5.0` |
| `DBUS.STARTUP_PROXY_MARGIN` | `BLUETOOTH.DBUS.STARTUP_PROXY_MARGIN` | `ASHA_DBUS_STARTUP_PROXY_MARGIN` | `--dbus-startup-proxy-margin` | `10.0` |
| `DBUS.AGENT_PROXY_TIMEOUT` | `BLUETOOTH.PAIRING.AGENT.AGENT_PROXY_TIMEOUT` | `ASHA_DBUS_AGENT_PROXY_TIMEOUT` | `--dbus-agent-proxy-timeout` | `10.0` |
| `DBUS.AGENT_WIRE_TIMEOUT` | `BLUETOOTH.PAIRING.AGENT.AGENT_WIRE_TIMEOUT` | `ASHA_DBUS_AGENT_WIRE_TIMEOUT` | `--dbus-agent-wire-timeout` | `5.0` |
| `DBUS.MANUAL_PAIR_PROXY_TIMEOUT` | `BLUETOOTH.PAIRING.MANUAL.MANUAL_PAIR_PROXY_TIMEOUT` | `ASHA_DBUS_MANUAL_PAIR_PROXY_TIMEOUT` | `--dbus-manual-pair-proxy-timeout` | `65.0` |
| `DBUS.MANUAL_PAIR_WIRE_TIMEOUT` | `BLUETOOTH.PAIRING.MANUAL.MANUAL_PAIR_WIRE_TIMEOUT` | `ASHA_DBUS_MANUAL_PAIR_WIRE_TIMEOUT` | `--dbus-manual-pair-wire-timeout` | `60.0` |
| `DBUS.ADAPTER_PROPERTY_TIMEOUT` | `BLUETOOTH.ADAPTER.POWER.ADAPTER_PROPERTY_TIMEOUT` | `ASHA_DBUS_ADAPTER_PROPERTY_TIMEOUT` | `--dbus-adapter-property-timeout` | `2.0` |
| `DBUS.DISCOVERY_TIMEOUT` | `BLUETOOTH.DISCOVERY.SCAN.DISCOVERY_TIMEOUT` | `ASHA_DBUS_DISCOVERY_TIMEOUT` | `--dbus-discovery-timeout` | `5.0` |
| `DBUS.POWER_OFF_TIMEOUT` | `BLUETOOTH.ADAPTER.POWER.POWER_OFF_TIMEOUT` | `ASHA_DBUS_POWER_OFF_TIMEOUT` | `--dbus-power-off-timeout` | `5.0` |
| `DBUS.ADVERTISEMENT_TIMEOUT` | `BLUETOOTH.ADVERTISEMENT.ADVERTISEMENT_TIMEOUT` | `ASHA_DBUS_ADVERTISEMENT_TIMEOUT` | `--dbus-advertisement-timeout` | `10.0` |
| `DBUS.ASYNC_WIRE_TIMEOUT_CAP` | `BLUETOOTH.DBUS.ASYNC_WIRE_TIMEOUT_CAP` | `ASHA_DBUS_ASYNC_WIRE_TIMEOUT_CAP` | `--dbus-async-wire-timeout-cap` | `10.0` |
| `DBUS.ASYNC_WIRE_BUDGET_FRACTION` | `BLUETOOTH.DBUS.ASYNC_WIRE_BUDGET_FRACTION` | `ASHA_DBUS_ASYNC_WIRE_BUDGET_FRACTION` | `--dbus-async-wire-budget-fraction` | `0.8` |
| `DBUS.AGENT` | `BLUETOOTH.PAIRING.AGENT.AGENT` | `ASHA_DBUS_AGENT` | `--dbus-agent` | `false` |
| `DBUS.AGENT_PROCEED_ON_FAILURE` | `BLUETOOTH.PAIRING.AGENT.AGENT_PROCEED_ON_FAILURE` | `ASHA_DBUS_AGENT_PROCEED_ON_FAILURE` | `--dbus-agent-proceed-on-failure` | `false` |
| `DBUS.POWER_CONTROL` | `BLUETOOTH.ADAPTER.POWER.POWER_CONTROL` | `ASHA_DBUS_POWER_CONTROL` | `--dbus-power-control` | `false` |
| `DBUS.SERVICE_NAME` | `BLUETOOTH.DBUS.SERVICE_NAME` | `ASHA_DBUS_SERVICE_NAME` | `--dbus-service-name` | `"org.bluez"` |
| `DBUS.ADAPTER_PATH` | `BLUETOOTH.ADAPTER.PATH.ADAPTER_PATH` | `ASHA_DBUS_ADAPTER_PATH` | `--dbus-adapter-path` | `"/org/bluez/hci0"` |
| `DBUS.AD_MANAGER_IFACE` | `BLUETOOTH.ADVERTISEMENT.AD_MANAGER_IFACE` | `ASHA_DBUS_AD_MANAGER_IFACE` | `--dbus-ad-manager-iface` | `"org.bluez.LEAdvertisingManager1"` |
| `DBUS.AD_PATH_BASE` | `BLUETOOTH.ADVERTISEMENT.AD_PATH_BASE` | `ASHA_DBUS_AD_PATH_BASE` | `--dbus-ad-path-base` | `"/org/bluez/example/advertisement"` |
| `DBUS.AD_IFACE` | `BLUETOOTH.ADVERTISEMENT.AD_IFACE` | `ASHA_DBUS_AD_IFACE` | `--dbus-ad-iface` | `"org.bluez.LEAdvertisement1"` |
| `DBUS.CALL_TIMEOUT` | `BLUETOOTH.DBUS.CALL_TIMEOUT` | `ASHA_DBUS_CALL_TIMEOUT` | `--dbus-call-timeout` | `15.0` |
| `DBUS.STARTUP_TIMEOUT` | `BLUETOOTH.DBUS.STARTUP_TIMEOUT` | `ASHA_DBUS_STARTUP_TIMEOUT` | `--dbus-startup-timeout` | `20.0` |
| `DBUS.STARTUP_POLL_INTERVAL` | `BLUETOOTH.DBUS.STARTUP_POLL_INTERVAL` | `ASHA_DBUS_STARTUP_POLL_INTERVAL` | `--dbus-startup-poll-interval` | `0.2` |
| `DBUS.CONNECT_TIMEOUT` | `BLUETOOTH.DBUS.CONNECT_TIMEOUT` | `ASHA_DBUS_CONNECT_TIMEOUT` | `--dbus-connect-timeout` | `30.0` |
| `DBUS.WORKER_JOIN_TIMEOUT` | `BLUETOOTH.DBUS.WORKER_JOIN_TIMEOUT` | `ASHA_DBUS_WORKER_JOIN_TIMEOUT` | `--dbus-worker-join-timeout` | `5.0` |
| `DBUS.PAIR_TIMEOUT` | `BLUETOOTH.PAIRING.HOUSEKEEPING.PAIR_TIMEOUT` | `ASHA_DBUS_PAIR_TIMEOUT` | `--dbus-pair-timeout` | `10.0` |
| `DBUS.PAIR_UNKNOWN_STATE_POLICY` | `BLUETOOTH.PAIRING.HOUSEKEEPING.PAIR_UNKNOWN_STATE_POLICY` | `ASHA_DBUS_PAIR_UNKNOWN_STATE_POLICY` | `--dbus-pair-unknown-state-policy` | `"fail_closed"` |
| `DBUS.MAINLOOP_START_DELAY` | `BLUETOOTH.DBUS.MAINLOOP_START_DELAY` | `ASHA_DBUS_MAINLOOP_START_DELAY` | `--dbus-mainloop-start-delay` | `0.05` |
| `DBUS.INTERFACE_WAIT_TIMEOUT` | `BLUETOOTH.DBUS.INTERFACE_WAIT_TIMEOUT` | `ASHA_DBUS_INTERFACE_WAIT_TIMEOUT` | `--dbus-interface-wait-timeout` | `5.0` |
| `DBUS.INTERFACE_WAIT_POLL_INTERVAL` | `BLUETOOTH.DBUS.INTERFACE_WAIT_POLL_INTERVAL` | `ASHA_DBUS_INTERFACE_WAIT_POLL_INTERVAL` | `--dbus-interface-wait-poll-interval` | `0.01` |
| `DBUS.PATH_MISS_LOG_INTERVAL` | `BLUETOOTH.DBUS.PATH_MISS_LOG_INTERVAL` | `ASHA_DBUS_PATH_MISS_LOG_INTERVAL` | `--dbus-path-miss-log-interval` | `30.0` |
| `DBUS.CACHE_MAX_SIZE` | `BLUETOOTH.DBUS.CACHE_MAX_SIZE` | `ASHA_DBUS_CACHE_MAX_SIZE` | `--dbus-cache-max-size` | `64` |
| `DBUS.CONNECT_PATH_RESOLVE_ATTEMPTS` | `BLUETOOTH.DBUS.CONNECT_PATH_RESOLVE_ATTEMPTS` | `ASHA_DBUS_CONNECT_PATH_RESOLVE_ATTEMPTS` | `--dbus-connect-path-resolve-attempts` | `2` |
| `DBUS.PATH_NEG_TTL` | `BLUETOOTH.DBUS.PATH_NEG_TTL` | `ASHA_DBUS_PATH_NEG_TTL` | `--dbus-path-neg-ttl` | `10.0` |
| `DBUS.PROP_SWEEP_RETRY_SECS` | `BLUETOOTH.DBUS.PROP_SWEEP_RETRY_SECS` | `ASHA_DBUS_PROP_SWEEP_RETRY_SECS` | `--dbus-prop-sweep-retry-secs` | `5.0` |
| `DBUS.PROP_READ_TIMEOUT` | `BLUETOOTH.DBUS.PROP_READ_TIMEOUT` | `ASHA_DBUS_PROP_READ_TIMEOUT` | `--dbus-prop-read-timeout` | `1.5` |
| `DBUS.PROP_SNIPPET_CHARS` | `BLUETOOTH.DBUS.PROP_SNIPPET_CHARS` | `ASHA_DBUS_PROP_SNIPPET_CHARS` | `--dbus-prop-snippet-chars` | `200` |
| `DBUS.SYSFS_ADAPTER_DIR` | `BLUETOOTH.ADAPTER.PATH.SYSFS_ADAPTER_DIR` | `ASHA_DBUS_SYSFS_ADAPTER_DIR` | `--dbus-sysfs-adapter-dir` | `"/sys/class/bluetooth"` |
| `DBUS.DEFAULT_ADAPTER` | `BLUETOOTH.ADAPTER.PATH.DEFAULT_ADAPTER` | `ASHA_DBUS_DEFAULT_ADAPTER` | `--dbus-default-adapter` | `"hci0"` |
| `DBUS.DEVICE_PATH_FMT` | `BLUETOOTH.DBUS.DEVICE_PATH_FMT` | `ASHA_DBUS_DEVICE_PATH_FMT` | `--dbus-device-path-fmt` | `"/org/bluez/%s/dev_%s"` |
| `DBUS.PROP_TOOL_ORDER` | `BLUETOOTH.DBUS.PROP_TOOL_ORDER` | `ASHA_DBUS_PROP_TOOL_ORDER` | `--dbus-prop-tool-order` | `["busctl", "dbus-send", "gdbus"]` |
| `DBUS.PROP_BUSCTL_COMMAND` | `BLUETOOTH.DBUS.PROP_BUSCTL_COMMAND` | `ASHA_DBUS_PROP_BUSCTL_COMMAND` | `--dbus-prop-busctl-command` | `["busctl"]` |
| `DBUS.PROP_DBUS_SEND_COMMAND` | `BLUETOOTH.DBUS.PROP_DBUS_SEND_COMMAND` | `ASHA_DBUS_PROP_DBUS_SEND_COMMAND` | `--dbus-prop-dbus-send-command` | `["dbus-send"]` |
| `DBUS.PROP_GDBUS_COMMAND` | `BLUETOOTH.DBUS.PROP_GDBUS_COMMAND` | `ASHA_DBUS_PROP_GDBUS_COMMAND` | `--dbus-prop-gdbus-command` | `["gdbus"]` |
| `DBUS.DEVICE_IFACE` | `BLUETOOTH.DBUS.DEVICE_IFACE` | `ASHA_DBUS_DEVICE_IFACE` | `--dbus-device-iface` | `"org.bluez.Device1"` |
| `DBUS.ADAPTER_IFACE` | `BLUETOOTH.ADAPTER.PATH.ADAPTER_IFACE` | `ASHA_DBUS_ADAPTER_IFACE` | `--dbus-adapter-iface` | `"org.bluez.Adapter1"` |
| `DBUS.GATT_SERVICE_IFACE` | `BLUETOOTH.DBUS.GATT_SERVICE_IFACE` | `ASHA_DBUS_GATT_SERVICE_IFACE` | `--dbus-gatt-service-iface` | `"org.bluez.GattService1"` |
| `DBUS.GATT_CHAR_IFACE` | `BLUETOOTH.DBUS.GATT_CHAR_IFACE` | `ASHA_DBUS_GATT_CHAR_IFACE` | `--dbus-gatt-char-iface` | `"org.bluez.GattCharacteristic1"` |
| `DBUS.OBJECT_MANAGER_IFACE` | `BLUETOOTH.DBUS.OBJECT_MANAGER_IFACE` | `ASHA_DBUS_OBJECT_MANAGER_IFACE` | `--dbus-object-manager-iface` | `"org.freedesktop.DBus.ObjectManager"` |
| `DBUS.AGENT_MANAGER_IFACE` | `BLUETOOTH.PAIRING.AGENT.AGENT_MANAGER_IFACE` | `ASHA_DBUS_AGENT_MANAGER_IFACE` | `--dbus-agent-manager-iface` | `"org.bluez.AgentManager1"` |
| `DBUS.AGENT_MANAGER_PATH` | `BLUETOOTH.PAIRING.AGENT.AGENT_MANAGER_PATH` | `ASHA_DBUS_AGENT_MANAGER_PATH` | `--dbus-agent-manager-path` | `"/org/bluez"` |
| `DBUS.AGENT_PATH` | `BLUETOOTH.PAIRING.AGENT.AGENT_PATH` | `ASHA_DBUS_AGENT_PATH` | `--dbus-agent-path` | `"/org/asha_manager/agent"` |
| `DBUS.AGENT_CAPABILITY` | `BLUETOOTH.PAIRING.AGENT.AGENT_CAPABILITY` | `ASHA_DBUS_AGENT_CAPABILITY` | `--dbus-agent-capability` | `"NoInputNoOutput"` |
| `DBUS.AGENT_IFACE` | `BLUETOOTH.PAIRING.AGENT.AGENT_IFACE` | `ASHA_DBUS_AGENT_IFACE` | `--dbus-agent-iface` | `"org.bluez.Agent1"` |
| `DBUS.MANUAL_PAIR_RETRYABLE_ERRORS` | `BLUETOOTH.PAIRING.MANUAL.MANUAL_PAIR_RETRYABLE_ERRORS` | `ASHA_DBUS_MANUAL_PAIR_RETRYABLE_ERRORS` | `--dbus-manual-pair-retryable-errors` | `["org.bluez.Error.ConnectionAttemptFailed"]` |
| `DBUS.MANUAL_PAIR_ABORT_ERROR` | `BLUETOOTH.PAIRING.MANUAL.MANUAL_PAIR_ABORT_ERROR` | `ASHA_DBUS_MANUAL_PAIR_ABORT_ERROR` | `--dbus-manual-pair-abort-error` | `"org.bluez.Error.Failed"` |
| `DBUS.MANUAL_PAIR_ABORT_DETAIL` | `BLUETOOTH.PAIRING.MANUAL.MANUAL_PAIR_ABORT_DETAIL` | `ASHA_DBUS_MANUAL_PAIR_ABORT_DETAIL` | `--dbus-manual-pair-abort-detail` | `"le-connection-abort-by-local"` |
| `DBUS.MANUAL_PAIR_REJECTED_ERRORS` | `BLUETOOTH.PAIRING.MANUAL.MANUAL_PAIR_REJECTED_ERRORS` | `ASHA_DBUS_MANUAL_PAIR_REJECTED_ERRORS` | `--dbus-manual-pair-rejected-errors` | `["org.bluez.Error.AuthenticationRejected", "org.bluez.Error.AuthenticationCanceled", "org.bluez.Error.AuthenticationFailed", "org.bluez.Error.AuthenticationTimeout", "org.bluez.Error.NotReady", "org.bluez.Error.NotSupported", "org.bluez.Error.AlreadyExists", "org.freedesktop.DBus.Error.UnknownObject"]` |
| `DBUS.CONNECT_UNKNOWN_OUTCOME_ERRORS` | `BLUETOOTH.DBUS.CONNECT_UNKNOWN_OUTCOME_ERRORS` | `ASHA_DBUS_CONNECT_UNKNOWN_OUTCOME_ERRORS` | `--dbus-connect-unknown-outcome-errors` | `["org.freedesktop.DBus.Error.NoReply", "org.freedesktop.DBus.Error.Timeout", "org.bluez.Error.InProgress"]` |
| `DBUS.DISCOVERY_IN_PROGRESS_ERRORS` | `BLUETOOTH.DISCOVERY.SCAN.DISCOVERY_IN_PROGRESS_ERRORS` | `ASHA_DBUS_DISCOVERY_IN_PROGRESS_ERRORS` | `--dbus-discovery-in-progress-errors` | `["org.bluez.Error.InProgress"]` |
| `DBUS.DISCOVERY_VERIFY_STOPPED_SIGNAL` | `BLUETOOTH.DISCOVERY.SCAN.DISCOVERY_VERIFY_STOPPED_SIGNAL` | `ASHA_DBUS_DISCOVERY_VERIFY_STOPPED_SIGNAL` | `--dbus-discovery-verify-stopped-signal` | `true` |
| `DBUS.MISSING_OBJECT_ERROR_MARKERS` | `BLUETOOTH.DBUS.MISSING_OBJECT_ERROR_MARKERS` | `ASHA_DBUS_MISSING_OBJECT_ERROR_MARKERS` | `--dbus-missing-object-error-markers` | `["UnknownObject"]` |
| `DBUS.STALE_OBJECT_ERROR_MARKERS` | `BLUETOOTH.DBUS.STALE_OBJECT_ERROR_MARKERS` | `ASHA_DBUS_STALE_OBJECT_ERROR_MARKERS` | `--dbus-stale-object-error-markers` | `["DoesNotExist"]` |
| `DBUS.GATT_READ_UNSUPPORTED_ERROR_SUFFIXES` | `BLUETOOTH.DBUS.GATT_READ_UNSUPPORTED_ERROR_SUFFIXES` | `ASHA_DBUS_GATT_READ_UNSUPPORTED_ERROR_SUFFIXES` | `--dbus-gatt-read-unsupported-error-suffixes` | `["NotSupported"]` |
| `DBUS.GATT_READ_TIMEOUT_ERROR_SUFFIXES` | `BLUETOOTH.DBUS.GATT_READ_TIMEOUT_ERROR_SUFFIXES` | `ASHA_DBUS_GATT_READ_TIMEOUT_ERROR_SUFFIXES` | `--dbus-gatt-read-timeout-error-suffixes` | `["NoReply", "Timeout", "TimedOut"]` |
| `DBUS.PAIR_TIMEOUT_ERROR_MARKERS` | `BLUETOOTH.PAIRING.HOUSEKEEPING.PAIR_TIMEOUT_ERROR_MARKERS` | `ASHA_DBUS_PAIR_TIMEOUT_ERROR_MARKERS` | `--dbus-pair-timeout-error-markers` | `["NoReply"]` |
| `DBUS.AGENT_CANCEL_ERROR` | `BLUETOOTH.PAIRING.AGENT.AGENT_CANCEL_ERROR` | `ASHA_DBUS_AGENT_CANCEL_ERROR` | `--dbus-agent-cancel-error` | `"org.bluez.Error.Canceled"` |
| `DBUS.PROPERTIES_IFACE` | `BLUETOOTH.DBUS.PROPERTIES_IFACE` | `ASHA_DBUS_PROPERTIES_IFACE` | `--dbus-properties-iface` | `"org.freedesktop.DBus.Properties"` |
| `DBUS.UUID_BASE_FMT` | `BLUETOOTH.DBUS.UUID_BASE_FMT` | `ASHA_DBUS_UUID_BASE_FMT` | `--dbus-uuid-base-fmt` | `"0000%s-0000-1000-8000-00805f9b34fb"` |
| `DBUS.SHORT_UUID_PATTERN` | `BLUETOOTH.DBUS.SHORT_UUID_PATTERN` | `ASHA_DBUS_SHORT_UUID_PATTERN` | `--dbus-short-uuid-pattern` | `"^[0-9a-f]{4}$"` |
| `DBUS.AGENT_AUTO_AUTHORIZE` | `BLUETOOTH.PAIRING.AGENT.AGENT_AUTO_AUTHORIZE` | `ASHA_DBUS_AGENT_AUTO_AUTHORIZE` | `--dbus-agent-auto-authorize` | `true` |
| `DBUS.WAIT_SAFETY_SLICE_S` | `BLUETOOTH.DBUS.WAIT_SAFETY_SLICE_S` | `ASHA_DBUS_WAIT_SAFETY_SLICE_S` | `--dbus-wait-safety-slice-s` | `1.0` |
| `SNAP.THREAD_ROLE_MAP` | `DIAGNOSTICS.SNAPSHOT.THREAD_ROLE_MAP` | `ASHA_SNAP_THREAD_ROLE_MAP` | `--snap-thread-role-map` | `{"scanner-enumerate": "Bluetooth discovery: known-device enumeration poll", "scanner-scanline": "Bluetooth discovery: bluetoothctl scan-line parser", "async-loop": "shared asyncio event loop", "asha-reader": "ASHA subprocess output reader/health monitor", "MainThread": "process main thread"}` |
| `SNAP.GATT_SEQ_PREFIX` | `DIAGNOSTICS.SNAPSHOT.GATT_SEQ_PREFIX` | `ASHA_SNAP_GATT_SEQ_PREFIX` | `--snap-gatt-seq-prefix` | `"gatt-seq-"` |
| `SNAP.GATT_SEQ_ROLE` | `DIAGNOSTICS.SNAPSHOT.GATT_SEQ_ROLE` | `ASHA_SNAP_GATT_SEQ_ROLE` | `--snap-gatt-seq-role` | `"GATT state-change per-device poke sequence"` |
| `SNAP.POOL_EXECUTOR_PREFIX` | `DIAGNOSTICS.SNAPSHOT.POOL_EXECUTOR_PREFIX` | `ASHA_SNAP_POOL_EXECUTOR_PREFIX` | `--snap-pool-executor-prefix` | `"ThreadPoolExecutor"` |
| `SNAP.POOL_EXECUTOR_ROLE` | `DIAGNOSTICS.SNAPSHOT.POOL_EXECUTOR_ROLE` | `ASHA_SNAP_POOL_EXECUTOR_ROLE` | `--snap-pool-executor-role` | `"thread pool worker"` |
| `SNAP.EMPTY_NAME_ROLE` | `DIAGNOSTICS.SNAPSHOT.EMPTY_NAME_ROLE` | `ASHA_SNAP_EMPTY_NAME_ROLE` | `--snap-empty-name-role` | `"unknown"` |
| `SNAP.UNCLASSIFIED_ROLE` | `DIAGNOSTICS.SNAPSHOT.UNCLASSIFIED_ROLE` | `ASHA_SNAP_UNCLASSIFIED_ROLE` | `--snap-unclassified-role` | `"unclassified"` |
| `PROCESS.REAP_MAX_ITER` | `RUNTIME.CLEANUP.REAP_MAX_ITER` | `ASHA_PROCESS_REAP_MAX_ITER` | `--process-reap-max-iter` | `50` |
| `PROCESS.REAP_SLEEP` | `RUNTIME.CLEANUP.REAP_SLEEP` | `ASHA_PROCESS_REAP_SLEEP` | `--process-reap-sleep` | `0.01` |
| `PROCESS.FORCE_KILL_TIMEOUT` | `ASHA.SINK.LIFECYCLE.POST_SIGKILL_WAIT_TIMEOUT` | `ASHA_PROCESS_FORCE_KILL_TIMEOUT` | `--process-force-kill-timeout` | `2.0` |
| `PROCESS.SCAN_WAIT_TIMEOUT` | `BLUETOOTH.DISCOVERY.SCAN.SCANNER_PROC_WAIT_TIMEOUT` | `ASHA_PROCESS_SCAN_WAIT_TIMEOUT` | `--process-scan-wait-timeout` | `5.0` |
| `HARDWARE_PROFILES.ENABLED` | `APP.HARDWARE_PROFILES.ENABLED` | `ASHA_HARDWARE_PROFILES_ENABLED` | `--hardware-profiles-enabled` | `false` |
| `HARDWARE_PROFILES.CONFIG_PATH` | `APP.HARDWARE_PROFILES.CONFIG_PATH` | `ASHA_HARDWARE_PROFILES_CONFIG_PATH` | `--hardware-profiles-config-path` | `""` |
| `HARDWARE_PROFILES.CACHE_ENABLED` | `APP.HARDWARE_PROFILES.CACHE_ENABLED` | `ASHA_HARDWARE_PROFILES_CACHE_ENABLED` | `--hardware-profiles-cache-enabled` | `true` |
| `HARDWARE_PROFILES.CACHE_PATH` | `APP.HARDWARE_PROFILES.CACHE_PATH` | `ASHA_HARDWARE_PROFILES_CACHE_PATH` | `--hardware-profiles-cache-path` | `""` |
| `DELAYS.OFF` | `RUNTIME.DELAYS.OFF` | `ASHA_DELAYS_OFF` | `--delays-off` | `true` |

### Documentation sync tool

The doc_sync tool synced the matrix and wiki descriptions from the
annotated `defaults.py`. The Python package — its description source —
was removed together with the Python package, and the tool was retired with it; its
last recorded run reported **0 drift** across all registered settings.
The successor gates are `tools/doc_check.py` (all Markdown against the
generated registry) and `tools/example_config.py --check`
(config.example.json against the registry); descriptions in the wiki
and in this catalog are now maintained directly.



## New keys (the native dual-output backend)

| Key | Default | Meaning |
| --- | --- | --- |
| `AUDIO.DUAL_BARRIER` | `strict` | The combined-output barrier: `strict` (both branches verified before forwarding reopens — the default), `independent` (per-branch flow control only; the two-device invariant is NOT enforced), `off` (no branch gating; legacy routing semantics). |
| `AUDIO.OUTPUT_VOLUME_MODE` | `auto` | The combined physical-output volume: `auto` (hardware when both targets' probes verify, else the identical software gain), `hardware` (identical verified node volume on both), `software` (identical branch gain on both). |
| `AUDIO.OUTPUT_VOLUME_DEFAULT` | `100` | The percent applied when the routing topology (re)materializes. |

Env/CLI spellings follow the registry convention
(`ASHA_AUDIO_DUAL_BARRIER` / `--dual-barrier`, etc.).
