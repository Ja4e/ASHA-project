# BT Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**31 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

Bluetooth setup/protocol and advertisement; inactive aliases marked.

### `BT.AD_LEGACY_ADVERTISING`

Boolean exported in the advertisement's LegacyAdvertising property. Preserves the historical True default; whether a daemon supports/honors this extension is daemon-dependent.

**Default:** `true`

**Values / validation:** True / False; cached with the advertisement profile; restart required.

- **Canonical name:** `BLUETOOTH.ADVERTISEMENT.AD_LEGACY_ADVERTISING` (CLI `--bluetooth-advertisement-ad-legacy-advertising`, ENV `ASHA_BLUETOOTH_ADVERTISEMENT_AD_LEGACY_ADVERTISING`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-ad-legacy-advertising` / `--no-bt-ad-legacy-advertising`
- **Default environment name:** `ASHA_BT_AD_LEGACY_ADVERTISING`

### `BT.AD_INTERFACE_WAIT_TIMEOUT`

Seconds advertisement setup may wait for the existing native D-Bus interface. Does not create a new bus or permit use before Agent1 readiness.

**Default:**

```json
5.0
```

**Values / validation:** number; minimum 0.001.

- **Canonical name:** `BLUETOOTH.ADVERTISEMENT.AD_INTERFACE_WAIT_TIMEOUT` (CLI `--bluetooth-advertisement-ad-interface-wait-timeout`, ENV `ASHA_BLUETOOTH_ADVERTISEMENT_AD_INTERFACE_WAIT_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-ad-interface-wait-timeout`
- **Environment:** `ASHA_BT_AD_INTERFACE_WAIT_TIMEOUT`

### `BT.USE_DBUS`

Captured in frozen `ScannerSettings.use_dbus`; validated before pool/process creation and consumed by real scanner tests. Session reconstruction required, not scanner stop/start. Bootstrap selects the backend class once; partial restart retains it. Runtime backend capability can constrain the configured preference.

True selects native BlueZ D-Bus backend; False selects bluetoothctl backend. GTK connection_scoped_cache requires True. GTK/default GLib context owns its existing event delivery; this is not a second-loop switch.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.DBUS.USE_DBUS` (CLI `--bluetooth-dbus-use-dbus`, ENV `ASHA_BLUETOOTH_DBUS_USE_DBUS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-use-dbus`
- **Environment:** `ASHA_BT_USE_DBUS`

### `BT.PAIR_BEFORE_CONNECT`

True makes the normal connection paths pair an unpaired device BEFORE any Connect() is issued: the authoritative BlueZ Paired/Bonded state is read first, an already paired/bonded device skips Pair() entirely, an unpaired device is paired and the outcome awaited definitively, and only a confirmed paired/bonded state proceeds to the ordinary connection request. A Pair that fails, times out, is rejected or remains unresolved never issues Connect(); an unknown pairing state follows DBUS.PAIR_UNKNOWN_STATE_POLICY (fail_closed is the default: no Pair, no Connect). False (the default) preserves the existing connect-first behavior. Both supported backends implement the gate: the D-Bus backend through its existing pair_device() contract, the bluetoothctl backend through an info/pair/info verification sequence. The explicit --manual-pairing workflow keeps precedence when both are enabled (its own pair-or-connect semantics run; the gate does not duplicate a Pair). Not applied to the GATT poke/pool write scripts whose GATT.SCRIPT_TEMPLATE embeds a connect verb: those run only for devices that already connected through a gated path, so their embedded connect targets an already-paired device. Pairing permission is a different concept (APP.PAIR_TRUST_ALL / APP.PAIR_TRUST_MACS) and is not changed by this key. Session bookkeeping that records paired=True is not consulted: the gate always reads the authoritative BlueZ state.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.PAIRING.HOUSEKEEPING.PAIR_BEFORE_CONNECT` (CLI `--bluetooth-pairing-housekeeping-pair-before-connect`, ENV `ASHA_BLUETOOTH_PAIRING_HOUSEKEEPING_PAIR_BEFORE_CONNECT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-pair-before-connect`
- **Environment:** `ASHA_BT_PAIR_BEFORE_CONNECT`
### `BT.INIT_POLL_INTERVAL`

Seconds between powered-state checks in ordinary bluetoothctl backend initialization; explicit --enable-bluetooth preflight has separate settings. The last sleep is clipped to the INIT_POWERED_TIMEOUT deadline. Captured once per session.

**Default:**

```json
1.0
```

**Values / validation:** finite seconds > 0 up to threading.TIMEOUT_MAX (zero busy-looped; negative made time.sleep raise).

- **Canonical name:** `BLUETOOTH.ADAPTER.POWER.INIT_POLL_INTERVAL` (CLI `--bluetooth-adapter-power-init-poll-interval`, ENV `ASHA_BLUETOOTH_ADAPTER_POWER_INIT_POLL_INTERVAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-init-poll-interval`
- **Environment:** `ASHA_BT_INIT_POLL_INTERVAL`

### `BT.INIT_POWERED_TIMEOUT`

Seconds cap for ordinary CLI initialization to observe Powered=yes; distinct from DBUS.STARTUP_TIMEOUT used by explicit preflight. Zero checks once. Expiry logs a warning and startup continues. Captured once per session.

**Default:**

```json
30.0
```

**Values / validation:** finite seconds 0..threading.TIMEOUT_MAX.

- **Canonical name:** `BLUETOOTH.ADAPTER.POWER.INIT_POWERED_TIMEOUT` (CLI `--bluetooth-adapter-power-init-powered-timeout`, ENV `ASHA_BLUETOOTH_ADAPTER_POWER_INIT_POWERED_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-init-powered-timeout`
- **Environment:** `ASHA_BT_INIT_POWERED_TIMEOUT`

### `BT.DISABLE_DISCOVERABLE_MODE`

'all' runs pool discoverable/pairable-off housekeeping after either role connects; 'primary' only after primary. Other strings (e.g. 'none') skip it. No schema enum is imposed; native/no-pool paths differ.

**Default:**

```json
"all"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.PAIRING.HOUSEKEEPING.DISABLE_DISCOVERABLE_MODE` (CLI `--bluetooth-pairing-housekeeping-disable-discoverable-mode`, ENV `ASHA_BLUETOOTH_PAIRING_HOUSEKEEPING_DISABLE_DISCOVERABLE_MODE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-disable-discoverable-mode`
- **Environment:** `ASHA_BT_DISABLE_DISCOVERABLE_MODE`

### `BT.POWERED_ON_MARKER`

Literal show-output substring interpreted as adapter powered on by CLI initialization, normally 'Powered: yes'. Native preflight reads properties instead.

**Default:**

```json
"Powered: yes"
```

**Values / validation:** nonblank single-line text without NUL (a blank marker matched any output).

- **Canonical name:** `BLUETOOTH.ADAPTER.POWER.POWERED_ON_MARKER` (CLI `--bluetooth-adapter-power-powered-on-marker`, ENV `ASHA_BLUETOOTH_ADAPTER_POWER_POWERED_ON_MARKER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-powered-on-marker`
- **Environment:** `ASHA_BT_POWERED_ON_MARKER`

### `BT.INIT_COMMANDS`

Matrix of argv commands for ordinary CLI initialization, executed in order. Defaults unblock Bluetooth then power it on. Native Agent1/preflight ordering is separate; do not use shell syntax. An empty matrix runs no command. Captured once per session as immutable tuples.

**Default:**

```json
[
  [
    "rfkill",
    "unblock",
    "bluetooth"
  ],
  [
    "bluetoothctl",
    "power",
    "on"
  ]
]
```

**Values / validation:** list of nonempty argv lists; each argv starts with a nonblank program name; no NUL.

- **Canonical name:** `BLUETOOTH.ADAPTER.POWER.INIT_COMMANDS` (CLI `--bluetooth-adapter-power-init-commands`, ENV `ASHA_BLUETOOTH_ADAPTER_POWER_INIT_COMMANDS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-init-commands`
- **Environment:** `ASHA_BT_INIT_COMMANDS`

### `BT.PAIR_INIT_COMMANDS`

Matrix of argv commands for CLI pair-mode initialization; defaults enable discoverability and a KeyboardDisplay agent. Not the GTK single-request Pair operation. An empty matrix runs no command. Captured once per session.

**Default:**

```json
[
  [
    "bluetoothctl",
    "discoverable",
    "on"
  ],
  [
    "bluetoothctl",
    "agent",
    "KeyboardDisplay"
  ]
]
```

**Values / validation:** list of nonempty argv lists; each argv starts with a nonblank program name; no NUL.

- **Canonical name:** `BLUETOOTH.PAIRING.AGENT.PAIR_INIT_COMMANDS` (CLI `--bluetooth-pairing-agent-pair-init-commands`, ENV `ASHA_BLUETOOTH_PAIRING_AGENT_PAIR_INIT_COMMANDS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-pair-init-commands`
- **Environment:** `ASHA_BT_PAIR_INIT_COMMANDS`

### `BT.NORMAL_AGENT_CMD`

argv for normal CLI agent setup outside pair mode; empty list skips this optional command. Does not control native DBUS.AGENT registration.

**Default:**

```json
[
  "bluetoothctl",
  "agent",
  "on"
]
```

**Values / validation:** argv list; empty skips; otherwise a nonblank program name first, no NUL.

- **Canonical name:** `BLUETOOTH.PAIRING.AGENT.NORMAL_AGENT_CMD` (CLI `--bluetooth-pairing-agent-normal-agent-cmd`, ENV `ASHA_BLUETOOTH_PAIRING_AGENT_NORMAL_AGENT_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-normal-agent-cmd`
- **Environment:** `ASHA_BT_NORMAL_AGENT_CMD`

### `BT.PAIRABLE_ON_CMD`

argv enabling pairability during CLI initialization; empty list skips it. May expose pairing opportunities to nearby devices.

**Default:**

```json
[
  "bluetoothctl",
  "pairable",
  "on"
]
```

**Values / validation:** argv list; empty skips; otherwise a nonblank program name first, no NUL.

- **Canonical name:** `BLUETOOTH.PAIRING.AGENT.PAIRABLE_ON_CMD` (CLI `--bluetooth-pairing-agent-pairable-on-cmd`, ENV `ASHA_BLUETOOTH_PAIRING_AGENT_PAIRABLE_ON_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-pairable-on-cmd`
- **Environment:** `ASHA_BT_PAIRABLE_ON_CMD`

### `BT.ADAPTER_PATH`

Compatibility name for DBUS.ADAPTER_PATH. Across both names resolve ENV > CLI > JSON > defaults; DBUS wins same-tier ties. Validated/captured adapter identity; session reconstruction required. No second adapter is created.

**Default:**

```json
"/org/bluez/hci0"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.ADAPTER.PATH.ADAPTER_PATH` (CLI `--bluetooth-adapter-path-adapter-path`, ENV `ASHA_BLUETOOTH_ADAPTER_PATH_ADAPTER_PATH`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-adapter-path`
- **Environment:** `ASHA_BT_ADAPTER_PATH`

### `BT.AD_MANAGER_IFACE`

Compatibility name for DBUS.AD_MANAGER_IFACE, used for native advertisement registration/unregistration. Cross-name ENV > CLI > JSON > defaults; DBUS wins same-tier ties. Validated snapshot; session reconstruction required.

**Default:**

```json
"org.bluez.LEAdvertisingManager1"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.ADVERTISEMENT.AD_MANAGER_IFACE` (CLI `--bluetooth-advertisement-ad-manager-iface`, ENV `ASHA_BLUETOOTH_ADVERTISEMENT_AD_MANAGER_IFACE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-ad-manager-iface`
- **Environment:** `ASHA_BT_AD_MANAGER_IFACE`

### `BT.AD_TYPE`

BlueZ LE advertisement Type: 'peripheral' (connectable) or 'broadcast' (nonconnectable). Validated as a two-value enum; actual controller support and acceptance are determined by the peer during registration.

**Default:**

```json
"peripheral"
```

**Values / validation:** peripheral / broadcast; captured profile; session restart required.

- **Canonical name:** `BLUETOOTH.ADVERTISEMENT.AD_TYPE` (CLI `--bluetooth-advertisement-ad-type`, ENV `ASHA_BLUETOOTH_ADVERTISEMENT_AD_TYPE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-ad-type`
- **Environment:** `ASHA_BT_AD_TYPE`

### `BT.AD_LOCAL_NAME`

LocalName advertised by the application, not a filter for hearing-device names. Requires advertisement enabled and accepted by BlueZ.

**Default:**

```json
"ASHA Stream"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.ADVERTISEMENT.AD_LOCAL_NAME` (CLI `--bluetooth-advertisement-ad-local-name`, ENV `ASHA_BLUETOOTH_ADVERTISEMENT_AD_LOCAL_NAME`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-ad-local-name`
- **Environment:** `ASHA_BT_AD_LOCAL_NAME`

### `BT.AD_INCLUDES`

List of BlueZ advertisement Includes tokens, default ['tx-power']; supported values depend on adapter SupportedIncludes. Empty list requests none; unsupported tokens may fail registration. The 'local-name' include is rejected because this profile always exports a LocalName property. NUL/blank tokens rejected.

**Default:**

```json
[
  "tx-power"
]
```

**Values / validation:** list.

- **Canonical name:** `BLUETOOTH.ADVERTISEMENT.AD_INCLUDES` (CLI `--bluetooth-advertisement-ad-includes`, ENV `ASHA_BLUETOOTH_ADVERTISEMENT_AD_INCLUDES`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-ad-includes`
- **Environment:** `ASHA_BT_AD_INCLUDES`

### `BT.AD_PATH_BASE`

Compatibility name for DBUS.AD_PATH_BASE, the exported advertisement object-path base. Cross-name ENV > CLI > JSON > defaults; DBUS wins same-tier ties. Validated frozen advertisement profile; session reconstruction required.

**Default:**

```json
"/org/bluez/example/advertisement"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.ADVERTISEMENT.AD_PATH_BASE` (CLI `--bluetooth-advertisement-ad-path-base`, ENV `ASHA_BLUETOOTH_ADVERTISEMENT_AD_PATH_BASE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-ad-path-base`
- **Environment:** `ASHA_BT_AD_PATH_BASE`

### `BT.REMOVE_CMD`

bluetoothctl removal verb followed by MAC; removes device/bond state when a removal policy is explicitly invoked. Not a disconnect synonym. One argv element; captured once by the bluetoothctl backend.

**Default:**

```json
"remove"
```

**Values / validation:** nonblank single-line text without NUL.

- **Canonical name:** `BLUETOOTH.CONNECTION.REMOVAL.REMOVE_CMD` (CLI `--bluetooth-connection-removal-remove-cmd`, ENV `ASHA_BLUETOOTH_CONNECTION_REMOVAL_REMOVE_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-remove-cmd`
- **Environment:** `ASHA_BT_REMOVE_CMD`

### `BT.DISCONNECT_CMD`

bluetoothctl disconnect verb followed by MAC; keeps pairing/bond state unlike remove. One argv element; captured once by the bluetoothctl backend.

**Default:**

```json
"disconnect"
```

**Values / validation:** nonblank single-line text without NUL.

- **Canonical name:** `BLUETOOTH.CONNECTION.REMOVAL.DISCONNECT_CMD` (CLI `--bluetooth-connection-removal-disconnect-cmd`, ENV `ASHA_BLUETOOTH_CONNECTION_REMOVAL_DISCONNECT_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-disconnect-cmd`
- **Environment:** `ASHA_BT_DISCONNECT_CMD`

### `BT.AGENT_OFF_CMD`

argv for CLI agent-off shutdown/fallback handling; not native Agent1 unregister itself. Existing fallback sequencing is preserved. Runs on full shutdown only.

**Default:**

```json
[
  "bluetoothctl",
  "agent",
  "off"
]
```

**Values / validation:** argv list; empty skips; otherwise a nonblank program name first, no NUL.

- **Canonical name:** `BLUETOOTH.PAIRING.AGENT.AGENT_OFF_CMD` (CLI `--bluetooth-pairing-agent-agent-off-cmd`, ENV `ASHA_BLUETOOTH_PAIRING_AGENT_AGENT_OFF_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-agent-off-cmd`
- **Environment:** `ASHA_BT_AGENT_OFF_CMD`

### `BT.POWER_OFF_CMD`

argv for CLI power-off shutdown/fallback handling. Native DBUS.POWER_CONTROL is a separate policy and does not erase existing fallback commands. Runs on full shutdown only.

**Default:**

```json
[
  "bluetoothctl",
  "power",
  "off"
]
```

**Values / validation:** argv list; empty skips; otherwise a nonblank program name first, no NUL.

- **Canonical name:** `BLUETOOTH.ADAPTER.POWER.POWER_OFF_CMD` (CLI `--bluetooth-adapter-power-power-off-cmd`, ENV `ASHA_BLUETOOTH_ADAPTER_POWER_POWER_OFF_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-power-off-cmd`
- **Environment:** `ASHA_BT_POWER_OFF_CMD`

### `BT.PAIRABLE_OFF_CMD`

argv for CLI pairability-off cleanup; does not itself disconnect all devices. Runs on full (not partial-restart) shutdown of the bluetoothctl backend.

**Default:**

```json
[
  "bluetoothctl",
  "pairable",
  "off"
]
```

**Values / validation:** argv list; empty skips; otherwise a nonblank program name first, no NUL.

- **Canonical name:** `BLUETOOTH.PAIRING.AGENT.PAIRABLE_OFF_CMD` (CLI `--bluetooth-pairing-agent-pairable-off-cmd`, ENV `ASHA_BLUETOOTH_PAIRING_AGENT_PAIRABLE_OFF_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-pairable-off-cmd`
- **Environment:** `ASHA_BT_PAIRABLE_OFF_CMD`

### `BT.VERIFY_CONNECTED_CMD`

Read-only bluetoothctl-compatible verification verb, followed by MAC. Uses the captured positive/negative/missing-marker profile; normally info. A custom peer must implement this read-only contract; syntax checks cannot prove that.

**Default:**

```json
"info"
```

**Validation:** Nonblank UTF-8 string without NUL; a custom peer must implement the read-only verification contract.

**Values / validation:** nonblank UTF-8 string without NUL.

- **Canonical name:** `BLUETOOTH.CONNECTION.MONITOR.VERIFY_CONNECTED_CMD` (CLI `--bluetooth-connection-monitor-verify-connected-cmd`, ENV `ASHA_BLUETOOTH_CONNECTION_MONITOR_VERIFY_CONNECTED_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **Cached verification field:** `ConnectionVerificationSettings.verify_cmd`
- **CLI:** `--bt-verify-connected-cmd`
- **Environment:** `ASHA_BT_VERIFY_CONNECTED_CMD` (default namespace)
- **Refresh:** session reconstruction; no hot refresh

### `BT.SHOW_CMD`

bluetoothctl controller-info verb used by initialization/power observation; must return compatible marker text. One argv element after BTP.BLUETOOTHCTL_CMD; the old silent 'show' substitution for an empty value is gone.

**Default:**

```json
"show"
```

**Values / validation:** nonblank single-line text without NUL.

- **Canonical name:** `BLUETOOTH.ADAPTER.POWER.SHOW_CMD` (CLI `--bluetooth-adapter-power-show-cmd`, ENV `ASHA_BLUETOOTH_ADAPTER_POWER_SHOW_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-show-cmd`
- **Environment:** `ASHA_BT_SHOW_CMD`

### `BT.CONNECTED_MARKER`

Literal positive Connected output substring for CLI verification. Success also requires absence of negative and missing-device markers. Native D-Bus checks boolean Device1 state instead. This does not establish GATT readiness.

**Default:**

```json
"Connected: yes"
```

**Validation:** Nonblank UTF-8 string without NUL. The three verification markers must not equal or contain one another.

**Values / validation:** nonblank UTF-8 string without NUL; verification markers must not overlap.

- **Canonical name:** `BLUETOOTH.CONNECTION.MONITOR.CONNECTED_MARKER` (CLI `--bluetooth-connection-monitor-connected-marker`, ENV `ASHA_BLUETOOTH_CONNECTION_MONITOR_CONNECTED_MARKER`); the registered name above and its own CLI/ENV names stay accepted
- **Cached verification field:** `ConnectionVerificationSettings.connected_marker`
- **CLI:** `--bt-connected-marker`
- **Environment:** `ASHA_BT_CONNECTED_MARKER` (default namespace)
- **Refresh:** session reconstruction; no hot refresh

### `BT.CONNECTED_NOT_MARKER`

Literal negative Connected substring in CLI verification. Positive+negative output is unconfirmed, never accepted as connected. Native D-Bus booleans remain authoritative; this is not the ASHA-log Connected:false re-arm marker.

**Active:** no longer reserved. Positive+negative output is unconfirmed, never accepted as connected. This does not override native D-Bus booleans or replace the ASHA-log re-arm marker.

**Default:**

```json
"Connected: no"
```

**Validation:** Nonblank UTF-8 string without NUL. The three verification markers must not equal or contain one another.

**Values / validation:** nonblank UTF-8 string without NUL; verification markers must not overlap.

- **Canonical name:** `BLUETOOTH.CONNECTION.MONITOR.CONNECTED_NOT_MARKER` (CLI `--bluetooth-connection-monitor-connected-not-marker`, ENV `ASHA_BLUETOOTH_CONNECTION_MONITOR_CONNECTED_NOT_MARKER`); the registered name above and its own CLI/ENV names stay accepted
- **Cached verification field:** `ConnectionVerificationSettings.disconnected_marker`
- **CLI:** `--bt-connected-not-marker`
- **Environment:** `ASHA_BT_CONNECTED_NOT_MARKER` (default namespace)
- **Refresh:** session reconstruction; no hot refresh

### `BT.AD_THREAD_JOIN_TIMEOUT`

Seconds allowed for the advertisement thread to join on stop; does not guarantee BlueZ has completed every remote cleanup step.

**Default:**

```json
2.0
```

**Values / validation:** finite number >= 0.

- **Canonical name:** `BLUETOOTH.ADVERTISEMENT.AD_THREAD_JOIN_TIMEOUT` (CLI `--bluetooth-advertisement-ad-thread-join-timeout`, ENV `ASHA_BLUETOOTH_ADVERTISEMENT_AD_THREAD_JOIN_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-ad-thread-join-timeout`
- **Environment:** `ASHA_BT_AD_THREAD_JOIN_TIMEOUT`

### `BT.RPA_FRESHNESS_S`

Seconds an object-path RPA stays the preferred connect candidate; 0 means never stale.

**Default:**

```json
300
```

**Values / validation:** integer; minimum 0. Session restart required.

- **Canonical name:** `BLUETOOTH.DEVICE.RPA_FRESHNESS_S` (CLI `--bluetooth-device-rpa-freshness-s`, ENV `ASHA_BLUETOOTH_DEVICE_RPA_FRESHNESS_S`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-rpa-freshness-s`
- **Environment:** `ASHA_BT_RPA_FRESHNESS_S`

### `BT.RSSI_PAIRED`

Minimum RSSI (-127..-1; 0 disables) that triggers auto-connection for a previously paired ASHA device observed advertising.

**Default:**

```json
-127
```

**Values / validation:** integer -127..0. Backend restart required.

- **Canonical name:** `BLUETOOTH.DEVICE.RSSI.PAIRED` (CLI `--bluetooth-device-rssi-paired`, ENV `ASHA_BLUETOOTH_DEVICE_RSSI_PAIRED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-rssi-paired`
- **Environment:** `ASHA_BT_RSSI_PAIRED`

### `BT.RSSI_UNPAIRED`

Minimum RSSI (-127..-1; 0 disables) that triggers pairing and connection for a previously unseen ASHA device observed advertising.

**Default:**

```json
-127
```

**Values / validation:** integer -127..0. Backend restart required.

- **Canonical name:** `BLUETOOTH.DEVICE.RSSI.UNPAIRED` (CLI `--bluetooth-device-rssi-unpaired`, ENV `ASHA_BLUETOOTH_DEVICE_RSSI_UNPAIRED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-rssi-unpaired`
- **Environment:** `ASHA_BT_RSSI_UNPAIRED`


[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---


