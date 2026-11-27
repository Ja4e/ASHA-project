# CONTROLLER Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**17 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

Bluetooth-wide recovery/exit blocking (opt-in; kernel rfkill authoritative).

### `CONTROLLER.OFF_ON_EXIT`

True requests Bluetooth-wide rfkill blocking on terminal application exit; False leaves this exit policy off. Affects all Bluetooth users, not just ASHA; hardware hard blocks cannot be overridden.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.CONTROLLER.RFKILL.OFF_ON_EXIT` (CLI `--bluetooth-controller-rfkill-off-on-exit`, ENV `ASHA_BLUETOOTH_CONTROLLER_RFKILL_OFF_ON_EXIT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--controller-off-on-exit`
- **Environment:** `ASHA_CONTROLLER_OFF_ON_EXIT`

### `CONTROLLER.RESTART_ENABLED`

True enables Bluetooth-wide off/on recovery after failed primary attempts while no primary is connected; False disables it. Secondary failures do not count. Not a bluetooth.service or audio restart.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.CONTROLLER.RECOVERY.RESTART_ENABLED` (CLI `--bluetooth-controller-recovery-restart-enabled`, ENV `ASHA_BLUETOOTH_CONTROLLER_RECOVERY_RESTART_ENABLED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--controller-restart-enabled`
- **Environment:** `ASHA_CONTROLLER_RESTART_ENABLED`

### `CONTROLLER.UNBLOCK_ON_FAILURE`

True makes one compensating unblock request when a controller recovery fails or cannot be confirmed after it already requested the Bluetooth-wide soft block, so a failed recovery does not leave Bluetooth blocked. Kernel state is re-observed first, only a radio that is still soft-blocked is unblocked, a hardware hard block is never overridden, and the request is never repeated; a failure after the unblock was requested is not compensated and the BlueZ power-on is not retried. False leaves Bluetooth as the failed recovery left it. Recovery stays disabled for the rest of the run either way.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.CONTROLLER.RECOVERY.UNBLOCK_ON_FAILURE` (CLI `--bluetooth-controller-recovery-unblock-on-failure`, ENV `ASHA_BLUETOOTH_CONTROLLER_RECOVERY_UNBLOCK_ON_FAILURE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--controller-unblock-on-failure`
- **Environment:** `ASHA_CONTROLLER_UNBLOCK_ON_FAILURE`

### `CONTROLLER.UNBLOCK_ON_LATE_CANCEL`

True makes the single compensating unblock of a cancelled recovery also cover a shutdown that cancels it after the block and the adapter off state are confirmed but before the unblock is requested (the final kernel observation and cancel check), so a cancel in that last window does not leave Bluetooth blocked. It follows the same rules as the earlier cancellation window: skipped when CONTROLLER.OFF_ON_EXIT turns Bluetooth off anyway, kernel state re-observed first, never past a hardware hard block, never repeated. False keeps the earlier behavior, where a cancel in that last window leaves the block in place. Affects all Bluetooth users, not just ASHA.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.CONTROLLER.RECOVERY.UNBLOCK_ON_LATE_CANCEL` (CLI `--bluetooth-controller-recovery-unblock-on-late-cancel`, ENV `ASHA_BLUETOOTH_CONTROLLER_RECOVERY_UNBLOCK_ON_LATE_CANCEL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--controller-unblock-on-late-cancel`
- **Environment:** `ASHA_CONTROLLER_UNBLOCK_ON_LATE_CANCEL`

### `CONTROLLER.FAILURE_THRESHOLD`

Count of consecutive completed primary failures needed to request recovery. Success/connected primary clears the failure run; cancellation is not a failed attempt.

**Default:**

```json
3
```

**Values / validation:** integer; minimum 1; maximum 100000.

- **Canonical name:** `BLUETOOTH.CONTROLLER.RECOVERY.FAILURE_THRESHOLD` (CLI `--bluetooth-controller-recovery-failure-threshold`, ENV `ASHA_BLUETOOTH_CONTROLLER_RECOVERY_FAILURE_THRESHOLD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--controller-failure-threshold`
- **Environment:** `ASHA_CONTROLLER_FAILURE_THRESHOLD`

### `CONTROLLER.MAX_RESTARTS`

Maximum controller recovery cycles per application run; 0 means unlimited. Still subject to primary-connected and shutdown guards.

**Default:**

```json
0
```

**Values / validation:** integer; minimum 0; maximum 100000.

- **Canonical name:** `BLUETOOTH.CONTROLLER.RECOVERY.MAX_RESTARTS` (CLI `--bluetooth-controller-recovery-max-restarts`, ENV `ASHA_BLUETOOTH_CONTROLLER_RECOVERY_MAX_RESTARTS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--controller-max-restarts`
- **Environment:** `ASHA_CONTROLLER_MAX_RESTARTS`

### `CONTROLLER.COMMAND_TIMEOUT`

Seconds allowed for each rfkill/optional GNOME control command. Availability is checked before mutation; no NetworkManager fallback.

**Default:**

```json
5.0
```

**Values / validation:** number; minimum 0.1; maximum 60.0.

- **Canonical name:** `BLUETOOTH.CONTROLLER.RFKILL.COMMAND_TIMEOUT` (CLI `--bluetooth-controller-rfkill-command-timeout`, ENV `ASHA_BLUETOOTH_CONTROLLER_RFKILL_COMMAND_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--controller-command-timeout`
- **Environment:** `ASHA_CONTROLLER_COMMAND_TIMEOUT`

### `CONTROLLER.STATE_TIMEOUT`

Seconds allowed to confirm authoritative kernel rfkill state after a change; timeout is failure, not permission to claim success.

**Default:**

```json
10.0
```

**Values / validation:** number; minimum 0.1; maximum 120.0.

- **Canonical name:** `BLUETOOTH.CONTROLLER.RECOVERY.STATE_TIMEOUT` (CLI `--bluetooth-controller-recovery-state-timeout`, ENV `ASHA_BLUETOOTH_CONTROLLER_RECOVERY_STATE_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--controller-state-timeout`
- **Environment:** `ASHA_CONTROLLER_STATE_TIMEOUT`

### `CONTROLLER.POLL_INTERVAL`

Seconds between controller-state checks; smaller values check more often without overriding STATE_TIMEOUT.

**Default:**

```json
0.1
```

**Values / validation:** number; minimum 0.01; maximum 2.0.

- **Canonical name:** `BLUETOOTH.CONTROLLER.RECOVERY.POLL_INTERVAL` (CLI `--bluetooth-controller-recovery-poll-interval`, ENV `ASHA_BLUETOOTH_CONTROLLER_RECOVERY_POLL_INTERVAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--controller-poll-interval`
- **Environment:** `ASHA_CONTROLLER_POLL_INTERVAL`

### `CONTROLLER.GDBUS_COMMAND`

argv prefix for optional GNOME rfkill D-Bus calls through gdbus; not the native BlueZ transport. Command availability is probed.

**Default:**

```json
[
  "gdbus"
]
```

**Values / validation:** list.

- **Canonical name:** `BLUETOOTH.CONTROLLER.RFKILL.GDBUS_COMMAND` (CLI `--bluetooth-controller-rfkill-gdbus-command`, ENV `ASHA_BLUETOOTH_CONTROLLER_RFKILL_GDBUS_COMMAND`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--controller-gdbus-command`
- **Environment:** `ASHA_CONTROLLER_GDBUS_COMMAND`

### `CONTROLLER.BUSCTL_COMMAND`

argv prefix for optional GNOME rfkill D-Bus calls through busctl. Direct /dev/rfkill is the non-GNOME path when available.

**Default:**

```json
[
  "busctl"
]
```

**Values / validation:** list.

- **Canonical name:** `BLUETOOTH.CONTROLLER.RFKILL.BUSCTL_COMMAND` (CLI `--bluetooth-controller-rfkill-busctl-command`, ENV `ASHA_BLUETOOTH_CONTROLLER_RFKILL_BUSCTL_COMMAND`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--controller-busctl-command`
- **Environment:** `ASHA_CONTROLLER_BUSCTL_COMMAND`

### `CONTROLLER.RFKILL_DEVICE`

Kernel rfkill control device opened by controller recovery for radio snapshots and, when mutations are allowed, soft-block changes; normally /dev/rfkill. Read-only unless recovery needs to write. No privilege escalation.

**Default:**

```json
"/dev/rfkill"
```

**Values / validation:** nonempty path without NUL; session restart required.

- **Canonical name:** `BLUETOOTH.CONTROLLER.RFKILL.RFKILL_DEVICE` (CLI `--bluetooth-controller-rfkill-rfkill-device`, ENV `ASHA_BLUETOOTH_CONTROLLER_RFKILL_RFKILL_DEVICE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--controller-rfkill-device`
- **Environment:** `ASHA_CONTROLLER_RFKILL_DEVICE`

### `CONTROLLER.GNOME_RFKILL_SERVICE`

Session-bus name of the GNOME rfkill service that controller recovery probes (NameHasOwner) and, when available, uses to change airplane mode. Kernel rfkill state stays authoritative.

**Default:**

```json
"org.gnome.SettingsDaemon.Rfkill"
```

**Values / validation:** D-Bus well-known bus name; session restart required.

- **Canonical name:** `BLUETOOTH.CONTROLLER.RFKILL.GNOME_RFKILL_SERVICE` (CLI `--bluetooth-controller-rfkill-gnome-rfkill-service`, ENV `ASHA_BLUETOOTH_CONTROLLER_RFKILL_GNOME_RFKILL_SERVICE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--controller-gnome-rfkill-service`
- **Environment:** `ASHA_CONTROLLER_GNOME_RFKILL_SERVICE`

### `CONTROLLER.GNOME_RFKILL_PATH`

Object path of the GNOME rfkill service.

**Default:**

```json
"/org/gnome/SettingsDaemon/Rfkill"
```

**Values / validation:** D-Bus object path; session restart required.

- **Canonical name:** `BLUETOOTH.CONTROLLER.RFKILL.GNOME_RFKILL_PATH` (CLI `--bluetooth-controller-rfkill-gnome-rfkill-path`, ENV `ASHA_BLUETOOTH_CONTROLLER_RFKILL_GNOME_RFKILL_PATH`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--controller-gnome-rfkill-path`
- **Environment:** `ASHA_CONTROLLER_GNOME_RFKILL_PATH`

### `CONTROLLER.GNOME_RFKILL_IFACE`

Interface that owns the GNOME airplane-mode property.

**Default:**

```json
"org.gnome.SettingsDaemon.Rfkill"
```

**Values / validation:** D-Bus interface name; session restart required.

- **Canonical name:** `BLUETOOTH.CONTROLLER.RFKILL.GNOME_RFKILL_IFACE` (CLI `--bluetooth-controller-rfkill-gnome-rfkill-iface`, ENV `ASHA_BLUETOOTH_CONTROLLER_RFKILL_GNOME_RFKILL_IFACE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--controller-gnome-rfkill-iface`
- **Environment:** `ASHA_CONTROLLER_GNOME_RFKILL_IFACE`

### `CONTROLLER.GNOME_AIRPLANE_PROPERTY`

Boolean property read to prove GNOME availability and set to block (true) or unblock (false) Bluetooth.

**Default:**

```json
"BluetoothAirplaneMode"
```

**Values / validation:** D-Bus member name ([A-Za-z_][A-Za-z0-9_]*); session restart required.

- **Canonical name:** `BLUETOOTH.CONTROLLER.RFKILL.GNOME_AIRPLANE_PROPERTY` (CLI `--bluetooth-controller-rfkill-gnome-airplane-property`, ENV `ASHA_BLUETOOTH_CONTROLLER_RFKILL_GNOME_AIRPLANE_PROPERTY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--controller-gnome-airplane-property`
- **Environment:** `ASHA_CONTROLLER_GNOME_AIRPLANE_PROPERTY`

### `CONTROLLER.GNOME_PROPERTIES_IFACE`

Properties interface whose Set method changes the GNOME property (BlueZ calls use DBUS.PROPERTIES_IFACE).

**Default:**

```json
"org.freedesktop.DBus.Properties"
```

**Values / validation:** D-Bus interface name; session restart required.

- **Canonical name:** `BLUETOOTH.CONTROLLER.RFKILL.GNOME_PROPERTIES_IFACE` (CLI `--bluetooth-controller-rfkill-gnome-properties-iface`, ENV `ASHA_BLUETOOTH_CONTROLLER_RFKILL_GNOME_PROPERTIES_IFACE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--controller-gnome-properties-iface`
- **Environment:** `ASHA_CONTROLLER_GNOME_PROPERTIES_IFACE`

[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---


