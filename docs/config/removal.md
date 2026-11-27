# REMOVAL Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**5 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

Optional policies for removing a hearing device from BlueZ at application exit or after explicitly configured failure conditions. Every policy is independent and defaults to disabled; an ordinary disconnection never removes a device by default.

### `REMOVAL.ON_EXIT`

True removes every connected hearing device from BlueZ during terminal application shutdown (after sessions are cancelled, before the backend is torn down; one bounded call per device, failures logged, shutdown unaffected). False (the default) preserves the existing exit behavior exactly. Not run by partial restarts. Independent from ASHA.PERSIST_ON_EXIT (the sink process lifecycle) and from LOCK.REMOVE_ON_EXIT (the lock file).

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.CONNECTION.REMOVAL.ON_EXIT` (CLI `--bluetooth-connection-removal-on-exit`, ENV `ASHA_BLUETOOTH_CONNECTION_REMOVAL_ON_EXIT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--removal-on-exit`
- **Environment:** `ASHA_REMOVAL_ON_EXIT`

### `REMOVAL.ON_ASHA_FAILURE`

True removes the session's devices from BlueZ when an unrecoverable ASHA session failure is declared (AshaCritical: monitor timeout, packet-loss stop, process critical exit or process death), before the existing restart request runs. False (the default) preserves the existing restart-only behavior. The removal covers the devices of the failed session; a healthy device is not spared because the failure is session-wide, and the intentionally-removed mark keeps the post-restart scanner from immediately re-pairing the same failure loop.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.CONNECTION.REMOVAL.ON_ASHA_FAILURE` (CLI `--bluetooth-connection-removal-on-asha-failure`, ENV `ASHA_BLUETOOTH_CONNECTION_REMOVAL_ON_ASHA_FAILURE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--removal-on-asha-failure`
- **Environment:** `ASHA_REMOVAL_ON_ASHA_FAILURE`

### `REMOVAL.ON_CONNECT_FAILURE`

True removes a device from BlueZ when a connection attempt ends in the connector's terminal device-not-available classification (the device object is gone from BlueZ: removed elsewhere, adapter powered off, stale path) -- the failure class the project already treats as permanent. False (the default) leaves the device paired and discoverable. Ambiguous outcomes (timeouts, InProgress, other failures) never take this policy; they belong to ON_RETRY_EXHAUSTED when that is enabled.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.CONNECTION.REMOVAL.ON_CONNECT_FAILURE` (CLI `--bluetooth-connection-removal-on-connect-failure`, ENV `ASHA_BLUETOOTH_CONNECTION_REMOVAL_ON_CONNECT_FAILURE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--removal-on-connect-failure`
- **Environment:** `ASHA_REMOVAL_ON_CONNECT_FAILURE`

### `REMOVAL.ON_RETRY_EXHAUSTED`

True removes a device from BlueZ when a full connection attempt -- one initial try plus the configured APP.CONNECT_MAX_RETRIES additional tries -- ends without a connection and without a permanent classification. False (the default) preserves the existing cooldown/retry behavior. The existing APP.REMOVE_ON_TIMEOUT switch keeps its independent meaning; this policy adds the retry-exhausted class, and both may run for the same failed attempt (the second remove is an idempotent no-op).

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.CONNECTION.REMOVAL.ON_RETRY_EXHAUSTED` (CLI `--bluetooth-connection-removal-on-retry-exhausted`, ENV `ASHA_BLUETOOTH_CONNECTION_REMOVAL_ON_RETRY_EXHAUSTED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--removal-on-retry-exhausted`
- **Environment:** `ASHA_REMOVAL_ON_RETRY_EXHAUSTED`

### `REMOVAL.ON_UNEXPECTED_DISCONNECT`

True removes a device from BlueZ when the connection monitor reports an unexpected device loss while the application keeps running. False (the default) preserves the existing reconnect behavior. Explicit teardown paths (application shutdown, the ASHA sink's own device-removal report, stale-MAC replacement) are not "unexpected" and never take this policy; nor do devices that a removal policy already marked intentionally removed.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.CONNECTION.REMOVAL.ON_UNEXPECTED_DISCONNECT` (CLI `--bluetooth-connection-removal-on-unexpected-disconnect`, ENV `ASHA_BLUETOOTH_CONNECTION_REMOVAL_ON_UNEXPECTED_DISCONNECT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--removal-on-unexpected-disconnect`
- **Environment:** `ASHA_REMOVAL_ON_UNEXPECTED_DISCONNECT`

[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---

