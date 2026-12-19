# BTP Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**40 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

bluetoothctl pool transactions, readiness and command/output protocol.

### `BTP.MAX_WORKERS`

Frozen integer 1..32; session reconstruction required. Governs idle retention and prefill, not simultaneous checkout: more children can be in flight. Invalid direct values now reject rather than silently becoming one.

Maximum retained persistent bluetoothctl processes in the GATT pool; not an in-flight concurrency cap. Frozen policy; session reconstruction required.

**Default:**

```json
3
```

**Values / validation:** integer; minimum 1; maximum 32.

- **Canonical name:** `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.POOL.MAX_WORKERS` (CLI `--bluetooth-transport-bluetoothctl-pool-max-workers`, ENV `ASHA_BLUETOOTH_TRANSPORT_BLUETOOTHCTL_POOL_MAX_WORKERS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-max-workers`
- **Environment:** `ASHA_BTP_MAX_WORKERS`

### `BTP.GATT_TIMEOUT`

Default seconds for the pool's GATT transaction/connect phase; callers may override. Also fallback readiness-wait cap when SERVICES_RESOLVED_TIMEOUT is empty.

**Default:**

```json
"random:6.0,10.0"
```

**Values / validation:** string; minimum 0.0; numeric wrapper (see [Numeric wrappers](README.md#numeric-wrappers)).

- **Canonical name:** `BLUETOOTH.GATT.WRITE.GATT_TIMEOUT` (CLI `--bluetooth-gatt-write-gatt-timeout`, ENV `ASHA_BLUETOOTH_GATT_WRITE_GATT_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-gatt-timeout`
- **Environment:** `ASHA_BTP_GATT_TIMEOUT`

### `BTP.SERVICES_RESOLVED_TIMEOUT`

String containing seconds or a numeric wrapper; empty string uses GATT_TIMEOUT. Upper bound for the pool's discovery-readiness wait, not GTK cache admission. 0 skips the wait.

**Default:**

```json
""
```

**Values / validation:** string; minimum 0.0; numeric wrapper (see [Numeric wrappers](README.md#numeric-wrappers)); empty string allowed.

- **Canonical name:** `BLUETOOTH.GATT.TRANSPORT.SERVICES_RESOLVED_TIMEOUT` (CLI `--bluetooth-gatt-transport-services-resolved-timeout`, ENV `ASHA_BLUETOOTH_GATT_TRANSPORT_SERVICES_RESOLVED_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-services-resolved-timeout`
- **Environment:** `ASHA_BTP_SERVICES_RESOLVED_TIMEOUT`

### `BTP.SERVICES_RESOLVED_UUID_HINT`

Service UUID whose presence may act as a practical readiness proxy in the bluetoothctl pool; empty string disables that proxy. GTK connection cache still requires actual Connected AND ServicesResolved.

**Default:**

```json
"0000fdf0-0000-1000-8000-00805f9b34fb"
```

**Values / validation:** empty, a 16-bit UUID (optionally 0x) or a canonical 128-bit UUID; session restart required.

- **Canonical name:** `BLUETOOTH.GATT.TRANSPORT.SERVICES_RESOLVED_UUID_HINT` (CLI `--bluetooth-gatt-transport-services-resolved-uuid-hint`, ENV `ASHA_BLUETOOTH_GATT_TRANSPORT_SERVICES_RESOLVED_UUID_HINT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-services-resolved-uuid-hint`
- **Environment:** `ASHA_BTP_SERVICES_RESOLVED_UUID_HINT`

### `BTP.SELECT_TIMEOUT`

Compatibility name for BTP.GATT_SELECT_TIMEOUT: the existing interactive characteristic-selection send budget, not PP.SELECT_TIMEOUT's select() slice. Cross-name ENV > CLI > JSON > defaults; GATT_SELECT_TIMEOUT wins same-tier ties. Validated and sampled once per pool lifetime; session reconstruction required.

**Default:**

```json
"random:0.5,1.5"
```

**Values / validation:** string; minimum 0.0; numeric wrapper (see [Numeric wrappers](README.md#numeric-wrappers)).

- **Canonical name:** `BLUETOOTH.GATT.WRITE.GATT_SELECT_TIMEOUT` (CLI `--bluetooth-gatt-write-gatt-select-timeout`, ENV `ASHA_BLUETOOTH_GATT_WRITE_GATT_SELECT_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-select-timeout`
- **Environment:** `ASHA_BTP_SELECT_TIMEOUT`

### `BTP.WRITE_DELAY`

Seconds of pacing after a confirmed echo-mode write and before the liveness echo; 0 removes that delay. Not GTK trigger timing.

**Default:**

```json
"random:0.05,0.15"
```

**Values / validation:** string; minimum 0.0; numeric wrapper (see [Numeric wrappers](README.md#numeric-wrappers)).

- **Canonical name:** `BLUETOOTH.GATT.WRITE.WRITE_DELAY` (CLI `--bluetooth-gatt-write-write-delay`, ENV `ASHA_BLUETOOTH_GATT_WRITE_WRITE_DELAY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-write-delay`
- **Environment:** `ASHA_BTP_WRITE_DELAY`

### `BTP.CONNECT_MARKER`

Literal bluetoothctl output substring interpreted as connect success; must match the chosen CLI's wording, not a translated UI label. Checked by the connection outcome profile and by BluetoothctlPool before any child. Empty disables this match (never matches) in the connector and in the pool's echo-mode GATT write too. Session restart.

**Default:**

```json
"Connection successful"
```

**Values / validation:** NUL-free valid UTF-8 string.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_MARKER` (CLI `--bluetooth-connection-attempt-connect-marker`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_CONNECT_MARKER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-connect-marker`
- **Environment:** `ASHA_BTP_CONNECT_MARKER`

### `BTP.ALREADY_CONNECTED_MARKER`

Literal output substring accepted when a connect finds the device already connected. Checked by the connection outcome profile and by BluetoothctlPool before any child. Empty disables this match (never matches) in the connector and in the pool's echo-mode GATT write too. Session restart.

**Default:**

```json
"already connected"
```

**Values / validation:** NUL-free valid UTF-8 string.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.ALREADY_CONNECTED_MARKER` (CLI `--bluetooth-connection-attempt-already-connected-marker`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_ALREADY_CONNECTED_MARKER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-already-connected-marker`
- **Environment:** `ASHA_BTP_ALREADY_CONNECTED_MARKER`

### `BTP.IN_PROGRESS_MARKER`

Output substring identifying an outstanding BlueZ Connect. Enables outcome polling rather than blindly issuing another connect.

**Default:**

```json
"org.bluez.Error.InProgress"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.IN_PROGRESS_MARKER` (CLI `--bluetooth-connection-attempt-in-progress-marker`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_IN_PROGRESS_MARKER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-in-progress-marker`
- **Environment:** `ASHA_BTP_IN_PROGRESS_MARKER`

### `BTP.GATT_SELECT_TIMEOUT`

Seconds allowed for interactive characteristic selection in the pool; independent of write/echo budgets.

**Default:**

```json
"random:0.5,1.5"
```

**Values / validation:** string; minimum 0.0; numeric wrapper (see [Numeric wrappers](README.md#numeric-wrappers)).

- **Canonical name:** `BLUETOOTH.GATT.WRITE.GATT_SELECT_TIMEOUT` (CLI `--bluetooth-gatt-write-gatt-select-timeout`, ENV `ASHA_BLUETOOTH_GATT_WRITE_GATT_SELECT_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-gatt-select-timeout`
- **Environment:** `ASHA_BTP_GATT_SELECT_TIMEOUT`

### `BTP.GATT_WRITE_TIMEOUT`

Seconds allowed for interactive write-success output; an expired wait does not prove the remote write did not happen.

**Default:**

```json
"random:2.0,4.0"
```

**Values / validation:** string; minimum 0.0; numeric wrapper (see [Numeric wrappers](README.md#numeric-wrappers)).

- **Canonical name:** `BLUETOOTH.GATT.WRITE.GATT_WRITE_TIMEOUT` (CLI `--bluetooth-gatt-write-gatt-write-timeout`, ENV `ASHA_BLUETOOTH_GATT_WRITE_GATT_WRITE_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-gatt-write-timeout`
- **Environment:** `ASHA_BTP_GATT_WRITE_TIMEOUT`

### `BTP.WRITE_SUCCESS_MARKER`

Literal write-success text required by echo-mode pool transactions before the liveness echo. Not physical-volume readback.

**Default:**

```json
"Write successful"
```

**Values / validation:** nonblank single-line text without NUL; session restart required.

- **Canonical name:** `BLUETOOTH.GATT.WRITE.WRITE_SUCCESS_MARKER` (CLI `--bluetooth-gatt-write-write-success-marker`, ENV `ASHA_BLUETOOTH_GATT_WRITE_WRITE_SUCCESS_MARKER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-write-success-marker`
- **Environment:** `ASHA_BTP_WRITE_SUCCESS_MARKER`

### `BTP.BLUETOOTHCTL_CMD`

The pool copies validated argv to an immutable tuple before
resources. Every persistent and returncode child launch gets a fresh list. Source
or call-list mutation cannot retarget later launches. Pool replacements also retain
the captured PP source template (fresh per-child random samples, no live reads).
Session reconstruction required; no hot refresh.

Captured in frozen `ScannerSettings.bluetoothctl_cmd`; validated before pool/process creation and consumed by real scanner tests. Session reconstruction required, not scanner stop/start. Scanner argv is copied; existing verification-profile ownership described below remains. Other consumers still require their own audit.

argv executable/prefix for bluetoothctl-compatible commands used by connection, discovery and CLI GATT paths. Not a shell command string. Every owner, including BluetoothctlPool, applies the same argv rule.

**Default:**

```json
[
  "bluetoothctl"
]
```

**Validation:** Nonempty string argv without NUL; copied to a tuple.

**Values / validation:** nonempty list of strings without NUL; first element nonempty.

- **Canonical name:** `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.BLUETOOTHCTL_CMD` (CLI `--bluetooth-transport-bluetoothctl-command-bluetoothctl-cmd`, ENV `ASHA_BLUETOOTH_TRANSPORT_BLUETOOTHCTL_COMMAND_BLUETOOTHCTL_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **Cached verification field:** `ConnectionVerificationSettings.argv`
- **CLI:** `--btp-bluetoothctl-cmd`
- **Environment:** `ASHA_BTP_BLUETOOTHCTL_CMD` (default namespace)
- **Refresh:** session reconstruction; no hot refresh

### `BTP.ECHO_TIMEOUT`

Seconds allowed for the post-write echo marker in an interactive pool transaction; tests session liveness rather than reading the characteristic.

**Default:**

```json
"random:4.0,6.0"
```

**Values / validation:** string; minimum 0.0; numeric wrapper (see [Numeric wrappers](README.md#numeric-wrappers)).

- **Canonical name:** `BLUETOOTH.GATT.WRITE.ECHO_TIMEOUT` (CLI `--bluetooth-gatt-write-echo-timeout`, ENV `ASHA_BLUETOOTH_GATT_WRITE_ECHO_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-echo-timeout`
- **Environment:** `ASHA_BTP_ECHO_TIMEOUT`

### `BTP.MARKER_PREFIX`

Prefix used to build unique echo transaction markers; choose text unlikely to occur in ordinary device output.

**Default:**

```json
"__ASHA_GATT_WRITE_OK_"
```

**Values / validation:** nonblank single-line text without NUL; session restart required.

- **Canonical name:** `BLUETOOTH.GATT.WRITE.MARKER_PREFIX` (CLI `--bluetooth-gatt-write-marker-prefix`, ENV `ASHA_BLUETOOTH_GATT_WRITE_MARKER_PREFIX`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-marker-prefix`
- **Environment:** `ASHA_BTP_MARKER_PREFIX`

### `BTP.GATT_METHOD`

'echo' uses persistent interactive sessions, write-success text and an echo marker. 'returncode' runs a one-shot script and uses process exit status; zero exit is weaker evidence. Does not select GTK D-Bus cache strategy.

**Default:**

```json
"echo"
```

**Values / validation:** 'echo' or 'returncode'; session restart required.

- **Canonical name:** `BLUETOOTH.GATT.WRITE.GATT_METHOD` (CLI `--bluetooth-gatt-write-gatt-method`, ENV `ASHA_BLUETOOTH_GATT_WRITE_GATT_METHOD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-gatt-method`
- **Environment:** `ASHA_BTP_GATT_METHOD`

### `BTP.CIRCUIT_THRESHOLD`

Count of consecutive failed pool GATT transactions that opens its circuit breaker. Frozen positive count; session reconstruction required. Not controller rfkill recovery threshold.

**Default:**

```json
5
```

**Values / validation:** positive platform-sized integer.

- **Canonical name:** `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.POOL.CIRCUIT_THRESHOLD` (CLI `--bluetooth-transport-bluetoothctl-pool-circuit-threshold`, ENV `ASHA_BLUETOOTH_TRANSPORT_BLUETOOTHCTL_POOL_CIRCUIT_THRESHOLD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-circuit-threshold`
- **Environment:** `ASHA_BTP_CIRCUIT_THRESHOLD`

### `BTP.CIRCUIT_COOLDOWN`

Seconds an open pool circuit refuses transactions before allowing a caller-initiated trial; no automatic resend of an uncertain write. Frozen policy; session reconstruction.

**Default:**

```json
30.0
```

**Values / validation:** finite nonnegative seconds.

- **Canonical name:** `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.POOL.CIRCUIT_COOLDOWN` (CLI `--bluetooth-transport-bluetoothctl-pool-circuit-cooldown`, ENV `ASHA_BLUETOOTH_TRANSPORT_BLUETOOTHCTL_POOL_CIRCUIT_COOLDOWN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-circuit-cooldown`
- **Environment:** `ASHA_BTP_CIRCUIT_COOLDOWN`

### `BTP.KILL_WAIT_TIMEOUT`

Validated and frozen before pool resources; session reconstruction
required. Partial pool restart and source edits do not refresh this value. See the
Values line for domains and limits.

Seconds to wait for a killed returncode-mode bluetoothctl process during final cleanup.

**Default:**

```json
5.0
```

**Values / validation:** number; minimum 0.1; maximum 60.0.

- **Canonical name:** `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.POOL.KILL_WAIT_TIMEOUT` (CLI `--bluetooth-transport-bluetoothctl-pool-kill-wait-timeout`, ENV `ASHA_BLUETOOTH_TRANSPORT_BLUETOOTHCTL_POOL_KILL_WAIT_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-kill-wait-timeout`
- **Environment:** `ASHA_BTP_KILL_WAIT_TIMEOUT`

### `BTP.HK_SETTLE`

Validated and frozen before pool resources; session reconstruction
required. Partial pool restart and source edits do not refresh this value. See the
Values line for domains and limits.

Seconds of output quiescence that can end connect-preparation housekeeping reads early.

**Default:**

```json
0.4
```

**Values / validation:** number; minimum 0.0; maximum 10.0.

- **Canonical name:** `BLUETOOTH.PAIRING.HOUSEKEEPING.HK_SETTLE` (CLI `--bluetooth-pairing-housekeeping-hk-settle`, ENV `ASHA_BLUETOOTH_PAIRING_HOUSEKEEPING_HK_SETTLE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-hk-settle`
- **Environment:** `ASHA_BTP_HK_SETTLE`

### `BTP.PAIRED_MARKER`

Validated and frozen before pool resources; session reconstruction
required. Partial pool restart and source edits do not refresh this value. See the
Values line for domains and limits.

Literal info-output substring indicating Paired=yes for housekeeping; keep consistent with the CLI protocol.

**Default:**

```json
"Paired: yes"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.PAIRING.HOUSEKEEPING.PAIRED_MARKER` (CLI `--bluetooth-pairing-housekeeping-paired-marker`, ENV `ASHA_BLUETOOTH_PAIRING_HOUSEKEEPING_PAIRED_MARKER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-paired-marker`
- **Environment:** `ASHA_BTP_PAIRED_MARKER`

### `BTP.BONDED_MARKER`

Validated and frozen before pool resources; session reconstruction
required. Partial pool restart and source edits do not refresh this value. See the
Values line for domains and limits.

Literal info-output substring indicating Bonded=yes; helps avoid destructive/unnecessary pairing work on existing bonds.

**Default:**

```json
"Bonded: yes"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.PAIRING.HOUSEKEEPING.BONDED_MARKER` (CLI `--bluetooth-pairing-housekeeping-bonded-marker`, ENV `ASHA_BLUETOOTH_PAIRING_HOUSEKEEPING_BONDED_MARKER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-bonded-marker`
- **Environment:** `ASHA_BTP_BONDED_MARKER`

### `BTP.TRUSTED_MARKER`

Validated and frozen before pool resources; session reconstruction
required. Partial pool restart and source edits do not refresh this value. See the
Values line for domains and limits.

Literal info-output substring indicating Trusted=yes; gates trust housekeeping.

**Default:**

```json
"Trusted: yes"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.PAIRING.HOUSEKEEPING.TRUSTED_MARKER` (CLI `--bluetooth-pairing-housekeeping-trusted-marker`, ENV `ASHA_BLUETOOTH_PAIRING_HOUSEKEEPING_TRUSTED_MARKER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-trusted-marker`
- **Environment:** `ASHA_BTP_TRUSTED_MARKER`

### `BTP.DISCOVERABLE_OFF_MARKER`

Validated and frozen before pool resources; session reconstruction
required. Partial pool restart and source edits do not refresh this value. See the
Values line for domains and limits.

Literal controller-output substring confirming discoverable mode is off during housekeeping.

**Default:**

```json
"Discoverable: no"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.PAIRING.HOUSEKEEPING.DISCOVERABLE_OFF_MARKER` (CLI `--bluetooth-pairing-housekeeping-discoverable-off-marker`, ENV `ASHA_BLUETOOTH_PAIRING_HOUSEKEEPING_DISCOVERABLE_OFF_MARKER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-discoverable-off-marker`
- **Environment:** `ASHA_BTP_DISCOVERABLE_OFF_MARKER`

### `BTP.PAIRABLE_OFF_MARKER`

Validated and frozen before pool resources; session reconstruction
required. Partial pool restart and source edits do not refresh this value. See the
Values line for domains and limits.

Literal controller-output substring confirming pairable mode is off during housekeeping.

**Default:**

```json
"Pairable: no"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.PAIRING.HOUSEKEEPING.PAIRABLE_OFF_MARKER` (CLI `--bluetooth-pairing-housekeeping-pairable-off-marker`, ENV `ASHA_BLUETOOTH_PAIRING_HOUSEKEEPING_PAIRABLE_OFF_MARKER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-pairable-off-marker`
- **Environment:** `ASHA_BTP_PAIRABLE_OFF_MARKER`

### `BTP.SERVICES_RESOLVED_POLL_INTERVAL`

Validated and frozen before pool resources; session reconstruction
required. Partial pool restart and source edits do not refresh this value. See the
Values line for domains and limits.

Seconds between bluetoothctl info polls while waiting for service discovery; the wait cap is separate.

**Default:**

```json
0.2
```

**Values / validation:** number; minimum 0.01; maximum 10.0.

- **Canonical name:** `BLUETOOTH.GATT.TRANSPORT.SERVICES_RESOLVED_POLL_INTERVAL` (CLI `--bluetooth-gatt-transport-services-resolved-poll-interval`, ENV `ASHA_BLUETOOTH_GATT_TRANSPORT_SERVICES_RESOLVED_POLL_INTERVAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-services-resolved-poll-interval`
- **Environment:** `ASHA_BTP_SERVICES_RESOLVED_POLL_INTERVAL`

### `BTP.DEVICE_NOT_AVAILABLE_MARKER`

Literal missing-device evidence during connector connect classification and shared CLI verification. Overrides positive verification text; does not turn an uncertain timeout into observed device absence.

**Default:**

```json
"not available"
```

**Validation:** Nonblank UTF-8 string without NUL. The three verification markers must not equal or contain one another.

**Values / validation:** nonblank UTF-8 string without NUL; verification markers must not overlap.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.DEVICE_NOT_AVAILABLE_MARKER` (CLI `--bluetooth-connection-attempt-device-not-available-marker`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_DEVICE_NOT_AVAILABLE_MARKER`); the registered name above and its own CLI/ENV names stay accepted
- **Cached verification field:** `ConnectionVerificationSettings.missing_marker`
- **CLI:** `--btp-device-not-available-marker`
- **Environment:** `ASHA_BTP_DEVICE_NOT_AVAILABLE_MARKER` (default namespace)
- **Refresh:** session reconstruction; no hot refresh

### `BTP.CONNECT_CMD`

Interactive connect verb, followed by MAC; used by the bluetoothctl pool, connector and secondary reconnect. Change only for a compatible replacement CLI.

**Default:**

```json
"connect"
```

**Values / validation:** nonblank single-line text without NUL.

- **Canonical name:** `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.CONNECT_CMD` (CLI `--bluetooth-transport-bluetoothctl-command-connect-cmd`, ENV `ASHA_BLUETOOTH_TRANSPORT_BLUETOOTHCTL_COMMAND_CONNECT_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-connect-cmd`
- **Environment:** `ASHA_BTP_CONNECT_CMD`

### `BTP.SHOW_CMD`

Read-only controller-state query used before discoverable/pairable housekeeping. Output must match the configured state markers. Separate from BT.SHOW_CMD, the manager's one-shot initialization/power query.

Controller-state query before discoverable/pairable housekeeping. Default `"show"`.
Captured in the command profile; nonblank single-line UTF-8 text without NUL/CR/LF.
Replacement commands must provide compatible marker-bearing output. Syntax validation
alone does not establish read-only semantics for arbitrary configured commands.
Session reconstruction required; no hot refresh.

**Default:**

```json
"show"
```

**Values / validation:** nonblank single-line UTF-8 text without NUL; session reconstruction.

- **Canonical name:** `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.SHOW_CMD` (CLI `--bluetooth-transport-bluetoothctl-command-show-cmd`, ENV `ASHA_BLUETOOTH_TRANSPORT_BLUETOOTHCTL_COMMAND_SHOW_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-show-cmd`
- **Environment:** `ASHA_BTP_SHOW_CMD`

### `BTP.INFO_CMD`

Interactive device-info verb, followed by MAC; output must still match configured markers/regexes.

**Default:**

```json
"info"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.INFO_CMD` (CLI `--bluetooth-transport-bluetoothctl-command-info-cmd`, ENV `ASHA_BLUETOOTH_TRANSPORT_BLUETOOTHCTL_COMMAND_INFO_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-info-cmd`
- **Environment:** `ASHA_BTP_INFO_CMD`

### `BTP.PAIR_CMD`

Interactive pairing verb used by CLI housekeeping, followed by MAC; separate from native manual Pair budgets.

**Default:**

```json
"pair"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.PAIR_CMD` (CLI `--bluetooth-transport-bluetoothctl-command-pair-cmd`, ENV `ASHA_BLUETOOTH_TRANSPORT_BLUETOOTHCTL_COMMAND_PAIR_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-pair-cmd`
- **Environment:** `ASHA_BTP_PAIR_CMD`

### `BTP.TRUST_CMD`

Interactive trust verb, followed by MAC; does not itself establish a connection.

**Default:**

```json
"trust"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.TRUST_CMD` (CLI `--bluetooth-transport-bluetoothctl-command-trust-cmd`, ENV `ASHA_BLUETOOTH_TRANSPORT_BLUETOOTHCTL_COMMAND_TRUST_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-trust-cmd`
- **Environment:** `ASHA_BTP_TRUST_CMD`

### `BTP.DISCOVERABLE_OFF_CMD`

Full interactive command line to disable discoverability during eligible post-connect housekeeping.

**Default:**

```json
"discoverable off"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.DISCOVERABLE_OFF_CMD` (CLI `--bluetooth-transport-bluetoothctl-command-discoverable-off-cmd`, ENV `ASHA_BLUETOOTH_TRANSPORT_BLUETOOTHCTL_COMMAND_DISCOVERABLE_OFF_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-discoverable-off-cmd`
- **Environment:** `ASHA_BTP_DISCOVERABLE_OFF_CMD`

### `BTP.PAIRABLE_OFF_CMD`

Full interactive command line to disable pairability during eligible post-connect housekeeping.

**Default:**

```json
"pairable off"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.PAIRABLE_OFF_CMD` (CLI `--bluetooth-transport-bluetoothctl-command-pairable-off-cmd`, ENV `ASHA_BLUETOOTH_TRANSPORT_BLUETOOTHCTL_COMMAND_PAIRABLE_OFF_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-pairable-off-cmd`
- **Environment:** `ASHA_BTP_PAIRABLE_OFF_CMD`

### `BTP.GATT_SELECT_ATTR_CMD`

Interactive characteristic-selection verb, followed by UUID. Custom one-shot SCRIPT_TEMPLATE is independent.

**Default:**

```json
"gatt.select-attribute"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.GATT_SELECT_ATTR_CMD` (CLI `--bluetooth-transport-bluetoothctl-command-gatt-select-attr-cmd`, ENV `ASHA_BLUETOOTH_TRANSPORT_BLUETOOTHCTL_COMMAND_GATT_SELECT_ATTR_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-gatt-select-attr-cmd`
- **Environment:** `ASHA_BTP_GATT_SELECT_ATTR_CMD`

### `BTP.GATT_WRITE_CMD`

Interactive write verb, followed by configured hex value. Changing it does not change UUID selection or retry policy.

**Default:**

```json
"gatt.write"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.GATT_WRITE_CMD` (CLI `--bluetooth-transport-bluetoothctl-command-gatt-write-cmd`, ENV `ASHA_BLUETOOTH_TRANSPORT_BLUETOOTHCTL_COMMAND_GATT_WRITE_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-gatt-write-cmd`
- **Environment:** `ASHA_BTP_GATT_WRITE_CMD`

### `BTP.ECHO_CMD`

Interactive liveness-echo verb, followed by a generated marker; required by pool echo mode.

**Default:**

```json
"echo"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.ECHO_CMD` (CLI `--bluetooth-transport-bluetoothctl-command-echo-cmd`, ENV `ASHA_BLUETOOTH_TRANSPORT_BLUETOOTHCTL_COMMAND_ECHO_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-echo-cmd`
- **Environment:** `ASHA_BTP_ECHO_CMD`

### `BTP.EXIT_CMD`

Final one-shot command when GATT.SCRIPT_TEMPLATE equals its canonical default (including an explicitly identical value). Custom templates remain untouched. Literal single-line text, not a format string. Cached profile; session reconstruction.

**Operational.** Supplies the final returncode-script command
only when GATT.SCRIPT_TEMPLATE equals its canonical default (including an explicitly
identical value). A different custom template remains authoritative. Literal percent
characters remain literal. Nonblank UTF-8 encodable text without NUL/CR/LF; validated
and frozen before resources. Session reconstruction required. Default rendered script
is unchanged. No echo-mode or persistent-child exit behavior is changed.

**Default:**

```json
"exit"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.TRANSPORT.BLUETOOTHCTL.COMMAND.EXIT_CMD` (CLI `--bluetooth-transport-bluetoothctl-command-exit-cmd`, ENV `ASHA_BLUETOOTH_TRANSPORT_BLUETOOTHCTL_COMMAND_EXIT_CMD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-exit-cmd`
- **Environment:** `ASHA_BTP_EXIT_CMD`

### `BTP.CONNECT_FAILURE_RECHECK_S`

Re-check window in seconds for a failed Connect reply in the monitor; 0 takes the reply at face value.

**Default:**

```json
2.0
```

**Values / validation:** number; minimum 0.0. Session restart required.

- **Canonical name:** `BLUETOOTH.GATT.TRANSPORT.CONNECT_FAILURE_RECHECK_S` (CLI `--bluetooth-gatt-transport-connect-failure-recheck-s`, ENV `ASHA_BLUETOOTH_GATT_TRANSPORT_CONNECT_FAILURE_RECHECK_S`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-connect-failure-recheck-s`
- **Environment:** `ASHA_BTP_CONNECT_FAILURE_RECHECK_S`

### `BTP.CONNECT_IN_PROGRESS_RECHECK_S`

Re-check window in seconds for an in-progress Connect reply in the monitor; 0 takes the reply at face value.

**Default:**

```json
6.0
```

**Values / validation:** number; minimum 0.0. Session restart required.

- **Canonical name:** `BLUETOOTH.GATT.TRANSPORT.CONNECT_IN_PROGRESS_RECHECK_S` (CLI `--bluetooth-gatt-transport-connect-in-progress-recheck-s`, ENV `ASHA_BLUETOOTH_GATT_TRANSPORT_CONNECT_IN_PROGRESS_RECHECK_S`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--btp-connect-in-progress-recheck-s`
- **Environment:** `ASHA_BTP_CONNECT_IN_PROGRESS_RECHECK_S`


[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---


