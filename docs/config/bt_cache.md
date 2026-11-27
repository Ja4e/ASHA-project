# BT_CACHE Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**4 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

Known-device enumeration cache, NOT the GTK characteristic cache.

### `BT_CACHE.FETCH_WAIT_TIMEOUT`

Seconds a caller waits for another caller's in-progress known-device fetch; expiry returns the last successful result, even if expired, or an empty result. Only overlapping callers wait; the scanner's enumeration worker, the one production caller, never overlaps itself. Only the bluetoothctl backend (BT.USE_DBUS false) uses it; not a native GATT cache lifetime.

**Default:**

```json
10.0
```

**Values / validation:** number > 0 (minimum 0.001) up to threading.TIMEOUT_MAX; session restart required.

- **Canonical name:** `BLUETOOTH.DISCOVERY.ENUMERATION.FETCH_WAIT_TIMEOUT` (CLI `--bluetooth-discovery-enumeration-fetch-wait-timeout`, ENV `ASHA_BLUETOOTH_DISCOVERY_ENUMERATION_FETCH_WAIT_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-cache-fetch-wait-timeout`
- **Environment:** `ASHA_BT_CACHE_FETCH_WAIT_TIMEOUT`

### `BT_CACHE.DEVICES_COMMAND`

bluetoothctl command appended to BTP.BLUETOOTHCTL_CMD as one argument to list known devices: 'devices' (default), or 'paired-devices' on BlueZ 5.64 and older. Rows must match REGEX.DEVICE_PATTERN. With bluetoothctl itself one argument cannot carry a filter such as 'devices Paired'; an unknown command exits nonzero and counts as a failed fetch. Only the bluetoothctl backend (BT.USE_DBUS false) uses it.

**Default:**

```json
"devices"
```

**Values / validation:** nonblank UTF-8 string without NUL; session restart required.

- **Canonical name:** `BLUETOOTH.DISCOVERY.ENUMERATION.DEVICES_COMMAND` (CLI `--bluetooth-discovery-enumeration-devices-command`, ENV `ASHA_BLUETOOTH_DISCOVERY_ENUMERATION_DEVICES_COMMAND`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-cache-devices-command`
- **Environment:** `ASHA_BT_CACHE_DEVICES_COMMAND`

### `BT_CACHE.TTL`

Seconds to reuse a successful known-device enumeration, including a valid empty result. 0 disables time-based reuse. A failed fetch is never reused as success (see NEGATIVE_TTL). Only the bluetoothctl backend (BT.USE_DBUS false) uses it; discovery stream behavior is separate.

**Default:**

```json
5.0
```

**Values / validation:** finite number >= 0; session restart required.

- **Canonical name:** `BLUETOOTH.DISCOVERY.ENUMERATION.TTL` (CLI `--bluetooth-discovery-enumeration-ttl`, ENV `ASHA_BLUETOOTH_DISCOVERY_ENUMERATION_TTL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-cache-ttl`
- **Environment:** `ASHA_BT_CACHE_TTL`

### `BT_CACHE.NEGATIVE_TTL`

Seconds to return an empty result without rerunning a failed known-device fetch (timeout, launch failure or nonzero exit of the devices command); 0 allows immediate retry. Failure is distinct from a successful empty device list. Only the bluetoothctl backend (BT.USE_DBUS false) uses it.

**Default:**

```json
2.0
```

**Values / validation:** finite number >= 0; session restart required.

- **Canonical name:** `BLUETOOTH.DISCOVERY.ENUMERATION.NEGATIVE_TTL` (CLI `--bluetooth-discovery-enumeration-negative-ttl`, ENV `ASHA_BLUETOOTH_DISCOVERY_ENUMERATION_NEGATIVE_TTL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--bt-cache-negative-ttl`
- **Environment:** `ASHA_BT_CACHE_NEGATIVE_TTL`

[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---


