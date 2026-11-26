# STARTUP Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**12 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

Explicit Bluetooth-enable preflight operation budgets.

### `STARTUP.COMMAND_TIMEOUT`

Seconds per OS/service setup command in explicit Bluetooth enable preflight; applies to the STARTUP.SERVICE_STATUS_CMD, SERVICE_START_CMD and RFKILL_UNBLOCK_CMD helpers, not every command in the application.

**Default:**

```json
30.0
```

**Values / validation:** number 0.001..threading.TIMEOUT_MAX; session restart required.

- **Canonical name:** `BLUETOOTH.ADAPTER.POWER.COMMAND_TIMEOUT` (CLI `--bluetooth-adapter-power-command-timeout`, ENV `ASHA_BLUETOOTH_ADAPTER_POWER_COMMAND_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--startup-command-timeout`
- **Environment:** `ASHA_STARTUP_COMMAND_TIMEOUT`

### `STARTUP.PROPERTY_CALL_TIMEOUT`

Seconds cap for each powered-state property call during preflight, further bounded by remaining overall readiness time.

**Default:**

```json
2.0
```

**Values / validation:** number 0.001..2147483.647 (D-Bus INT_MAX milliseconds); session restart required.

- **Canonical name:** `BLUETOOTH.ADAPTER.POWER.PROPERTY_CALL_TIMEOUT` (CLI `--bluetooth-adapter-power-property-call-timeout`, ENV `ASHA_BLUETOOTH_ADAPTER_POWER_PROPERTY_CALL_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--startup-property-call-timeout`
- **Environment:** `ASHA_STARTUP_PROPERTY_CALL_TIMEOUT`

### `STARTUP.RFKILL_SYSFS_DIR`

Kernel rfkill class directory read by --enable-bluetooth to find Bluetooth radios (rfkill*/type, name, soft, hard); normally /sys/class/rfkill. Read only, never written and never run under sudo. Not the /dev/rfkill control device.

**Default:**

```json
"/sys/class/rfkill"
```

**Values / validation:** nonempty path without NUL; session restart required.

- **Canonical name:** `BLUETOOTH.ADAPTER.POWER.RFKILL_SYSFS_DIR` (CLI `--bluetooth-adapter-power-rfkill-sysfs-dir`, ENV `ASHA_BLUETOOTH_ADAPTER_POWER_RFKILL_SYSFS_DIR`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--startup-rfkill-sysfs-dir`
- **Environment:** `ASHA_STARTUP_RFKILL_SYSFS_DIR`

### `STARTUP.SERVICE_STATUS_CMD`

argv that reports the Bluetooth service state during --enable-bluetooth. Its stdout and exit status must follow `systemctl is-active`: active/activating/reloading continue, inactive or failed (exit 0 or 3) request SERVICE_START_CMD, anything else aborts. An empty list skips the service check and start (hosts without systemd, or bluetoothd managed elsewhere). Runs unprivileged, with LC_ALL=C.

**Default:**

```json
[
  "systemctl",
  "is-active",
  "bluetooth.service"
]
```

**Values / validation:** list of NUL-free argv strings, empty or with a nonblank executable; session restart required.

- **Canonical name:** `BLUETOOTH.ADAPTER.POWER.SERVICE_STATUS_CMD` (CLI `--bluetooth-adapter-power-service-status-cmd`, ENV `ASHA_BLUETOOTH_ADAPTER_POWER_SERVICE_STATUS_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--startup-service-status-cmd`
- **Environment:** `ASHA_STARTUP_SERVICE_STATUS_CMD`

### `STARTUP.SERVICE_START_CMD`

argv that starts the Bluetooth service when SERVICE_STATUS_CMD reports inactive or failed. It runs unprivileged first; only on a permission error is the same argv rerun as `sudo -- <argv>` (the sudo prefix is fixed, no shell). Configure only a trusted command. Unused when SERVICE_STATUS_CMD is empty.

**Default:**

```json
[
  "systemctl",
  "--no-ask-password",
  "start",
  "bluetooth.service"
]
```

**Values / validation:** list of NUL-free argv strings with a nonblank executable (required when SERVICE_STATUS_CMD is nonempty); session restart required.

- **Canonical name:** `BLUETOOTH.ADAPTER.POWER.SERVICE_START_CMD` (CLI `--bluetooth-adapter-power-service-start-cmd`, ENV `ASHA_BLUETOOTH_ADAPTER_POWER_SERVICE_START_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--startup-service-start-cmd`
- **Environment:** `ASHA_STARTUP_SERVICE_START_CMD`

### `STARTUP.RFKILL_UNBLOCK_CMD`

argv that clears a Bluetooth soft block during --enable-bluetooth, only when RFKILL_SYSFS_DIR shows one. It runs unprivileged first; only on a permission error is the same argv rerun as `sudo -- <argv>` (fixed prefix, no shell). Configure only a trusted command. A hard block is never overridden.

**Default:**

```json
[
  "rfkill",
  "unblock",
  "bluetooth"
]
```

**Values / validation:** list of NUL-free argv strings with a nonblank executable; session restart required.

- **Canonical name:** `BLUETOOTH.ADAPTER.POWER.RFKILL_UNBLOCK_CMD` (CLI `--bluetooth-adapter-power-rfkill-unblock-cmd`, ENV `ASHA_BLUETOOTH_ADAPTER_POWER_RFKILL_UNBLOCK_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--startup-rfkill-unblock-cmd`
- **Environment:** `ASHA_STARTUP_RFKILL_UNBLOCK_CMD`

### `STARTUP.HELPER_LOCALE`

LC_ALL value for the unprivileged --enable-bluetooth helpers, so their output and error text are stable for the matching below. Empty leaves the inherited locale.

**Default:**

```json
"C"
```

**Values / validation:** NUL-free text without = (empty inherits the environment); session restart required.

- **Canonical name:** `BLUETOOTH.ADAPTER.POWER.HELPER_LOCALE` (CLI `--bluetooth-adapter-power-helper-locale`, ENV `ASHA_BLUETOOTH_ADAPTER_POWER_HELPER_LOCALE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--startup-helper-locale`
- **Environment:** `ASHA_STARTUP_HELPER_LOCALE`

### `STARTUP.PERMISSION_ERROR_MARKERS`

Case-insensitive substrings of a failed helper's stderr that mean it lacked permission; only then is the same argv rerun as `sudo -- <argv>` (the prefix is fixed). Empty never escalates.

**Default:**

```json
[
  "permission denied",
  "operation not permitted",
  "access denied",
  "interactive authentication required",
  "authentication is required",
  "not authorized",
  "not permitted"
]
```

**Values / validation:** list of nonempty NUL-free strings; session restart required.

- **Canonical name:** `BLUETOOTH.ADAPTER.POWER.PERMISSION_ERROR_MARKERS` (CLI `--bluetooth-adapter-power-permission-error-markers`, ENV `ASHA_BLUETOOTH_ADAPTER_POWER_PERMISSION_ERROR_MARKERS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--startup-permission-error-markers`
- **Environment:** `ASHA_STARTUP_PERMISSION_ERROR_MARKERS`

### `STARTUP.SERVICE_ACTIVE_STATES`

SERVICE_STATUS_CMD stdout values (exit 0) that mean the service is running; nothing is started.

**Default:**

```json
[
  "active"
]
```

**Values / validation:** list of nonempty NUL-free strings, disjoint from the other state lists; session restart required.

- **Canonical name:** `BLUETOOTH.ADAPTER.POWER.SERVICE_ACTIVE_STATES` (CLI `--bluetooth-adapter-power-service-active-states`, ENV `ASHA_BLUETOOTH_ADAPTER_POWER_SERVICE_ACTIVE_STATES`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--startup-service-active-states`
- **Environment:** `ASHA_STARTUP_SERVICE_ACTIVE_STATES`

### `STARTUP.SERVICE_TRANSITION_STATES`

SERVICE_STATUS_CMD stdout values meaning the service is changing state; startup continues to the adapter wait without a start request.

**Default:**

```json
[
  "activating",
  "reloading"
]
```

**Values / validation:** list of nonempty NUL-free strings, disjoint from the other state lists; session restart required.

- **Canonical name:** `BLUETOOTH.ADAPTER.POWER.SERVICE_TRANSITION_STATES` (CLI `--bluetooth-adapter-power-service-transition-states`, ENV `ASHA_BLUETOOTH_ADAPTER_POWER_SERVICE_TRANSITION_STATES`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--startup-service-transition-states`
- **Environment:** `ASHA_STARTUP_SERVICE_TRANSITION_STATES`

### `STARTUP.SERVICE_STARTABLE_STATES`

SERVICE_STATUS_CMD stdout values meaning the service is stopped; SERVICE_START_CMD is requested when the exit status is in SERVICE_STARTABLE_EXIT_CODES. Any other state aborts (no blind elevated start).

**Default:**

```json
[
  "inactive",
  "failed"
]
```

**Values / validation:** list of nonempty NUL-free strings, disjoint from the other state lists; empty never starts; session restart required.

- **Canonical name:** `BLUETOOTH.ADAPTER.POWER.SERVICE_STARTABLE_STATES` (CLI `--bluetooth-adapter-power-service-startable-states`, ENV `ASHA_BLUETOOTH_ADAPTER_POWER_SERVICE_STARTABLE_STATES`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--startup-service-startable-states`
- **Environment:** `ASHA_STARTUP_SERVICE_STARTABLE_STATES`

### `STARTUP.SERVICE_STARTABLE_EXIT_CODES`

SERVICE_STATUS_CMD exit statuses accepted with a startable state (`systemctl is-active` exits 3 when inactive).

**Default:**

```json
[
  0,
  3
]
```

**Values / validation:** list of integers 0..255; empty never starts; session restart required.

- **Canonical name:** `BLUETOOTH.ADAPTER.POWER.SERVICE_STARTABLE_EXIT_CODES` (CLI `--bluetooth-adapter-power-service-startable-exit-codes`, ENV `ASHA_BLUETOOTH_ADAPTER_POWER_SERVICE_STARTABLE_EXIT_CODES`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--startup-service-startable-exit-codes`
- **Environment:** `ASHA_STARTUP_SERVICE_STARTABLE_EXIT_CODES`

[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---

