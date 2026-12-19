# APP Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**96 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

Application policy, capacity, scheduling and service-specific budgets.

### `APP.AUDIO_START_MIN_PRIMARY`

Minimum connected primary count for the audio-start readiness policy; count, not a global connection cap. 0 removes this count requirement where checked.

**Default:**

```json
1
```

**Values / validation:** integer 0..sys.maxsize.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.AUDIO_START_MIN_PRIMARY` (CLI `--bluetooth-connection-attempt-audio-start-min-primary`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_AUDIO_START_MIN_PRIMARY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-audio-start-min-primary`
- **Environment:** `ASHA_APP_AUDIO_START_MIN_PRIMARY`

### `APP.AUDIO_START_MIN_SECONDARY`

Minimum connected secondary count for audio-start readiness policy; selection mode still matters. 0 removes this count requirement where checked.

**Default:**

```json
1
```

**Values / validation:** integer 0..sys.maxsize.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.AUDIO_START_MIN_SECONDARY` (CLI `--bluetooth-connection-attempt-audio-start-min-secondary`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_AUDIO_START_MIN_SECONDARY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-audio-start-min-secondary`
- **Environment:** `ASHA_APP_AUDIO_START_MIN_SECONDARY`

### `APP.TRACE_STALE_AFTER`

Seconds after which a retained connect trace is considered stale for diagnostics; does not cancel an active connection by itself.

**Default:**

```json
300.0
```

**Values / validation:** number; minimum 0.001.

- **Canonical name:** `LOGGING.DIAGNOSTICS.TRACE_STALE_AFTER` (CLI `--logging-diagnostics-trace-stale-after`, ENV `ASHA_LOGGING_DIAGNOSTICS_TRACE_STALE_AFTER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-trace-stale-after`
- **Environment:** `ASHA_APP_TRACE_STALE_AFTER`

### `APP.CONFIG_PATH`

Installed JSON configuration path; '~' expands to the user home. --config/--app-config-path selects another file; ASHA_APP_CONFIG_PATH wins. No automatic ./config.json discovery.

**Default:**

```json
"~/.config/asha_manager/config.json"
```

**Values / validation:** string.

- **Canonical name:** `APP.PATHS.CONFIG_PATH` (CLI `--app-paths-config-path`, ENV `ASHA_APP_PATHS_CONFIG_PATH`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-config-path`
- **Environment:** `ASHA_APP_CONFIG_PATH`

### `APP.POST_CONNECT_POOL_SIZE`

Worker count for post-connect tails such as trust/pair/readiness housekeeping; separate from connection admission limits.

**Default:**

```json
4
```

**Values / validation:** integer; minimum 1; maximum 64.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.POST_CONNECT_POOL_SIZE` (CLI `--bluetooth-connection-attempt-post-connect-pool-size`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_POST_CONNECT_POOL_SIZE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-post-connect-pool-size`
- **Environment:** `ASHA_APP_POST_CONNECT_POOL_SIZE`

### `APP.AUDIO_START_POOL_SIZE`

Worker count for deferred audio startup; more workers do not bypass existing readiness/state guards.

**Default:**

```json
1
```

**Values / validation:** integer; minimum 1; maximum 32.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.AUDIO_START_POOL_SIZE` (CLI `--bluetooth-connection-attempt-audio-start-pool-size`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_AUDIO_START_POOL_SIZE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-audio-start-pool-size`
- **Environment:** `ASHA_APP_AUDIO_START_POOL_SIZE`

### `APP.CONNECT_PROC_KILL_WAIT`

Seconds of grace between terminate and kill when cleaning up a live bluetoothctl connect client after the connection outcome.

**Default:**

```json
0.4
```

**Values / validation:** number; minimum 0.0; maximum 30.0.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_PROC_KILL_WAIT` (CLI `--bluetooth-connection-attempt-connect-proc-kill-wait`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_CONNECT_PROC_KILL_WAIT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-connect-proc-kill-wait`
- **Environment:** `ASHA_APP_CONNECT_PROC_KILL_WAIT`

### `APP.PRE_CONNECT_POLL_INTERVAL`

Seconds per interruptible pre-connect delay slice; affects shutdown/cancellation responsiveness.

**Default:**

```json
0.05
```

**Values / validation:** number; minimum 0.001; maximum 1.0.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.PRE_CONNECT_POLL_INTERVAL` (CLI `--bluetooth-connection-attempt-pre-connect-poll-interval`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_PRE_CONNECT_POLL_INTERVAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-pre-connect-poll-interval`
- **Environment:** `ASHA_APP_PRE_CONNECT_POLL_INTERVAL`

### `APP.DBUS_PROBE_TIMEOUT`

Seconds for the authoritative Connected property probe used in connection-outcome classification.

**Default:**

```json
1.0
```

**Values / validation:** number; minimum 0.1; maximum 60.0.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.DBUS_PROBE_TIMEOUT` (CLI `--bluetooth-connection-attempt-dbus-probe-timeout`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_DBUS_PROBE_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-dbus-probe-timeout`
- **Environment:** `ASHA_APP_DBUS_PROBE_TIMEOUT`

### `APP.CONNECT_FAILURE_COOLDOWN_THRESHOLD`

Definitive consecutive failure count that activates per-address cooldown; uncertainty/cancellation is not automatically a definitive failure.

**Default:**

```json
1
```

**Values / validation:** integer; minimum 1; maximum 100.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_FAILURE_COOLDOWN_THRESHOLD` (CLI `--bluetooth-connection-attempt-connect-failure-cooldown-threshold`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_CONNECT_FAILURE_COOLDOWN_THRESHOLD`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-connect-failure-cooldown-threshold`
- **Environment:** `ASHA_APP_CONNECT_FAILURE_COOLDOWN_THRESHOLD`

### `APP.CONNECT_FAILURE_HISTORY_MAX`

Maximum per-address failure-history entries retained for cooldown bookkeeping; not the number of allowed connected devices.

**Default:**

```json
512
```

**Values / validation:** integer; minimum 10; maximum 100000.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_FAILURE_HISTORY_MAX` (CLI `--bluetooth-connection-attempt-connect-failure-history-max`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_CONNECT_FAILURE_HISTORY_MAX`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-connect-failure-history-max`
- **Environment:** `ASHA_APP_CONNECT_FAILURE_HISTORY_MAX`

### `APP.CONNECT_RAW_SNIPPET_CHARS`

Character limit for raw bluetoothctl output excerpts in connect-retry diagnostics.

**Default:**

```json
120
```

**Values / validation:** integer; minimum 20; maximum 10000.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_RAW_SNIPPET_CHARS` (CLI `--bluetooth-connection-attempt-connect-raw-snippet-chars`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_CONNECT_RAW_SNIPPET_CHARS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-connect-raw-snippet-chars`
- **Environment:** `ASHA_APP_CONNECT_RAW_SNIPPET_CHARS`

### `APP.SECONDARY_SINGLE_DEVICE_MAX`

Effective secondary cap when SECONDARY_SINGLE_DEVICE_MODE=True; substitutes for SECONDARY_MAX_CONNECTIONS. The global MAX_DEVICES reservation cap still applies. Zero removes only this secondary cap, including in single-device mode. Frozen DeviceCapacitySettings; session reconstruction.

**Default:**

```json
1
```

**Values / validation:** exact integer; minimum 0; maximum 16.

- **Canonical name:** `APP.SESSION.DEVICES.SECONDARY_SINGLE_DEVICE_MAX` (CLI `--app-session-devices-secondary-single-device-max`, ENV `ASHA_APP_SESSION_DEVICES_SECONDARY_SINGLE_DEVICE_MAX`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-secondary-single-device-max`
- **Environment:** `ASHA_APP_SECONDARY_SINGLE_DEVICE_MAX`

### `APP.EXIT_CODE_STARTUP_FAILED`

Process exit status for startup exceptions; integer 0..255, normally nonzero for failure.

**Default:**

```json
1
```

**Values / validation:** integer; minimum 0; maximum 255.

- **Canonical name:** `RUNTIME.PROCESS.EXIT_CODE_STARTUP_FAILED` (CLI `--runtime-process-exit-code-startup-failed`, ENV `ASHA_RUNTIME_PROCESS_EXIT_CODE_STARTUP_FAILED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-exit-code-startup-failed`
- **Environment:** `ASHA_APP_EXIT_CODE_STARTUP_FAILED`

### `APP.EXIT_CODE_FORCED_SHUTDOWN`

Exit status used by forced shutdown/watchdog termination; normally nonzero.

**Default:**

```json
1
```

**Values / validation:** integer; minimum 0; maximum 255.

- **Canonical name:** `RUNTIME.PROCESS.EXIT_CODE_FORCED_SHUTDOWN` (CLI `--runtime-process-exit-code-forced-shutdown`, ENV `ASHA_RUNTIME_PROCESS_EXIT_CODE_FORCED_SHUTDOWN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-exit-code-forced-shutdown`
- **Environment:** `ASHA_APP_EXIT_CODE_FORCED_SHUTDOWN`

### `APP.REPO_URL`

Git repository cloned (GIT_CMD + URL + CLONE_DIR) only when ASHA.SINK_SOURCE is 'external' (the default), ASHA.AUTO_BUILD is on, the sink binary is missing and CLONE_DIR does not exist; an existing checkout is never re-cloned or re-pointed. Empty is accepted (a needed clone then fails). Not used when ASHA.SINK_SOURCE is 'internal'. Trust the repository before compiling/running it.

**Default:**

```json
"https://github.com/thewierdnut/asha_pipewire_sink.git"
```

**Values / validation:** string without NUL; session restart required.

- **Canonical name:** `ASHA.SINK.SOURCE.REPO_URL` (CLI `--asha-sink-source-repo-url`, ENV `ASHA_ASHA_SINK_SOURCE_REPO_URL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-repo-url`
- **Environment:** `ASHA_APP_REPO_URL`

### `APP.CLONE_DIR`

Local ASHA source/checkout directory of the 'external' sink source (ASHA.SINK_SOURCE), also used to locate the sink binary CLONE_DIR/BUILD_SUBDIR/EXECUTABLE_NAME even with AUTO_BUILD off; '~' expands to home once at startup; a relative path uses the working directory. Not used when ASHA.SINK_SOURCE is 'internal' (see ASHA_BUILD.INTERNAL_DIR).

**Default:**

```json
"~/asha_pipewire_sink"
```

**Values / validation:** string without NUL; session restart required.

- **Canonical name:** `ASHA.SINK.SOURCE.CLONE_DIR` (CLI `--asha-sink-source-clone-dir`, ENV `ASHA_ASHA_SINK_SOURCE_CLONE_DIR`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-clone-dir`
- **Environment:** `ASHA_APP_CLONE_DIR`

### `APP.EXPECTED_COMMIT`

Known-good commit of the sink source. Required (nonempty) when ASHA.AUTO_BUILD is on and ASHA.SINK_SOURCE is 'external', checked before startup; with VERIFY_COMMIT it must equal the stripped GIT_REV_PARSE_CMD output exactly (the full hash for the default command; no surrounding whitespace). With ASHA.SINK_SOURCE 'internal' it is optional: when set and VERIFY_COMMIT is on it is compared with the stripped content of the bundled source's commit manifest (ASHA_BUILD.SOURCE_COMMIT_FILE); empty skips that comparison because the bundled source ships with this application. It is never checked out, and an existing binary is not verified.

**Default:**

```json
""
```

**Values / validation:** string without NUL; session restart required.

- **Canonical name:** `ASHA.SINK.SOURCE.EXPECTED_COMMIT` (CLI `--asha-sink-source-expected-commit`, ENV `ASHA_ASHA_SINK_SOURCE_EXPECTED_COMMIT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-expected-commit`
- **Environment:** `ASHA_APP_EXPECTED_COMMIT`

### `APP.VERIFY_COMMIT`

True compares the checkout revision with EXPECTED_COMMIT before a build and refuses to build on mismatch; False builds without that comparison. Does not authenticate arbitrary source code.

**Default:**

```json
true
```

**Values / validation:** True / False; session restart required.

- **Canonical name:** `ASHA.SINK.SOURCE.VERIFY_COMMIT` (CLI `--asha-sink-source-verify-commit`, ENV `ASHA_ASHA_SINK_SOURCE_VERIFY_COMMIT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-verify-commit`
- **Environment:** `ASHA_APP_VERIFY_COMMIT`

### `APP.MAX_DEVICES`

Global connected/reserved device cap across primary and secondary roles; secondary-specific limits cannot exceed this effective global capacity.

**Default:**

```json
2
```

**Values / validation:** integer; minimum 1; maximum 16.

- **Canonical name:** `APP.SESSION.DEVICES.MAX_DEVICES` (CLI `--app-session-devices-max-devices`, ENV `ASHA_APP_SESSION_DEVICES_MAX_DEVICES`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-max-devices`
- **Environment:** `ASHA_APP_MAX_DEVICES`

### `APP.PRIORITY_PRIMARY`

Stable primary-first ordering within known-device enumeration batches only. False preserves backend order. No capacity reservation, preemption, live-event reordering, or manual-control effect. Existing name/admission rules remain. Frozen ScannerSettings; session reconstruction. Activates historical True default.

**Operational, with user-selected batch-order semantics.** True
stably dispatches primary-name matches first in each known-device enumeration batch;
False preserves backend order. Relative order within each group is retained. Matching
is case-sensitive substring matching, not a new identity rule.

Default True was previously ignored and now changes mixed-batch dispatch order.
This does not reserve capacity, preempt work, guarantee connection completion order,
reorder live discovery events, or affect manual controls. Existing admission filters
and disabled-discovery behavior remain. Frozen ScannerSettings; session reconstruction
required, no hot refresh. Use `--no-app-priority-primary` to select False.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.DISCOVERY.FILTERS.PRIORITY_PRIMARY` (CLI `--bluetooth-discovery-filters-priority-primary`, ENV `ASHA_BLUETOOTH_DISCOVERY_FILTERS_PRIORITY_PRIMARY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-priority-primary`
- **Environment:** `ASHA_APP_PRIORITY_PRIMARY`

### `APP.SEPARATE_BOOLEAN`

Unsupported historical separation policy: no operation is defined. False preserves existing behavior. True is explicitly rejected by configuration preflight before startup side effects, per user decision; no feature/alias is invented.

**Default:**

```json
false
```

**Values / validation:** False only (True unsupported).

- **Canonical name:** `APP.COMPATIBILITY.SEPARATE_BOOLEAN` (CLI `--app-compatibility-separate-boolean`, ENV `ASHA_APP_COMPATIBILITY_SEPARATE_BOOLEAN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-separate-boolean`
- **Environment:** `ASHA_APP_SEPARATE_BOOLEAN`

### `APP.FILTER_DFU`

Independent automatic DFU admission gate. True rejects names matching REGEX.DFU_PATTERN in scanner dispatch, connector and secondary reconnect admission. Default identity chosen by user: standalone DFU token, case-insensitive. False skips this gate only; explicit BLACKLIST entries still apply. Manual controls independent. Frozen DfuFilterSettings; session reconstruction required. Activates old default True.

Now operational: independent automatic exclusion using REGEX.DFU_PATTERN, whose default
is the user-selected standalone case-insensitive DFU token. Applied in scanner dispatch,
connector admission and secondary reconnect admission. False skips only this gate;
BLACKLIST remains independent. Manual controls remain separate. Frozen profile,
session reconstruction required. Activating previously ignored default True changes
admission even when the blacklist is cleared. See CONFIGURATION.md for exact boundaries.

**Default:** `true`

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.DISCOVERY.FILTERS.FILTER_DFU` (CLI `--bluetooth-discovery-filters-filter-dfu`, ENV `ASHA_BLUETOOTH_DISCOVERY_FILTERS_FILTER_DFU`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-filter-dfu` / `--no-app-filter-dfu`
- **Environment:** `ASHA_APP_FILTER_DFU`

### `APP.PRE_CONNECT_DELAY`

Seconds of interruptible wait before an admitted connect attempt; separate from the post-connection DELAY group.

**Default:**

```json
"random:1.5,2.5"
```

**Values / validation:** number; minimum 0.0; maximum 60.0; numeric wrapper (see [Numeric wrappers](README.md#numeric-wrappers)).

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.PRE_CONNECT_DELAY` (CLI `--bluetooth-connection-attempt-pre-connect-delay`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_PRE_CONNECT_DELAY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-pre-connect-delay`
- **Environment:** `ASHA_APP_PRE_CONNECT_DELAY`

### `APP.RETRY_DELAY`

Seconds between existing connection retry attempts; does not create extra retries or authorize GATT write repetition.

**Default:**

```json
"random:0.4,1.0"
```

**Values / validation:** number; minimum 0.0; maximum 300.0; numeric wrapper (see [Numeric wrappers](README.md#numeric-wrappers)).

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.RETRY_DELAY` (CLI `--bluetooth-connection-attempt-retry-delay`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_RETRY_DELAY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-retry-delay`
- **Environment:** `ASHA_APP_RETRY_DELAY`

### `APP.DEFAULT_RETRY_INTERVAL`

RESERVED/UNWIRED: no established generic retry consumer. Use the actual APP/RECONN/BTP operation-specific controls.

**Default:**

```json
0.0
```

**Values / validation:** number.

- **Canonical name:** `APP.COMPATIBILITY.RESERVED.DEFAULT_RETRY_INTERVAL` (CLI `--app-compatibility-reserved-default-retry-interval`, ENV `ASHA_APP_COMPATIBILITY_RESERVED_DEFAULT_RETRY_INTERVAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-default-retry-interval`
- **Environment:** `ASHA_APP_DEFAULT_RETRY_INTERVAL`

### `APP.MAX_TIMEOUT`

USER-DEFERRED/UNWIRED numeric wrapper. User declined introducing an initial-connection deadline; preserve unlimited initial waiting for configured devices. No application-wide deadline consumes this value; service-specific budgets unchanged.

USER-DEFERRED/UNWIRED: user declined introducing an initial-connection deadline. No application-wide deadline consumes this recipe; existing operation-specific budgets remain unchanged.

**Default:**

```json
"random:600,1200"
```

**Values / validation:** string; minimum 0.0; numeric wrapper (see [Numeric wrappers](README.md#numeric-wrappers)).

- **Canonical name:** `APP.COMPATIBILITY.RESERVED.MAX_TIMEOUT` (CLI `--app-compatibility-reserved-max-timeout`, ENV `ASHA_APP_COMPATIBILITY_RESERVED_MAX_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-max-timeout`
- **Environment:** `ASHA_APP_MAX_TIMEOUT`

### `APP.CONNECT_ATTEMPT_TIMEOUT`

Seconds budget for connection attempts. Sync CLI retries use it per iteration; async CLI shares an outer budget; native D-Bus Connect has its own wire deadline/margin.

**Default:**

```json
"random:25.0,45.0"
```

**Values / validation:** number; minimum 0.1; maximum 300.0; numeric wrapper (see [Numeric wrappers](README.md#numeric-wrappers)).

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_ATTEMPT_TIMEOUT` (CLI `--bluetooth-connection-attempt-connect-attempt-timeout`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_CONNECT_ATTEMPT_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-connect-attempt-timeout`
- **Environment:** `ASHA_APP_CONNECT_ATTEMPT_TIMEOUT`

### `APP.TIMEOUT_QS`

Seconds for the ASHA reader's readiness-progress watchdog once armed; properties/state progress clears it. Not the GTK write timeout. Nonpositive values retain immediate-expiry behavior once armed, not disablement.

**Default:**

```json
30
```

**Values / validation:** finite seconds.

- **Canonical name:** `ASHA.STREAM.READINESS.TIMEOUT_QS` (CLI `--asha-stream-readiness-timeout-qs`, ENV `ASHA_ASHA_STREAM_READINESS_TIMEOUT_QS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-timeout-qs`
- **Environment:** `ASHA_APP_TIMEOUT_QS`

### `APP.DEBUG`

True enables DEBUG logging globally; False uses INFO. DBUS.TRACE can separately promote or suppress detailed D-Bus traces.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `LOGGING.LEVELS.DEBUG` (CLI `--logging-levels-debug`, ENV `ASHA_LOGGING_LEVELS_DEBUG`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-debug`
- **Environment:** `ASHA_APP_DEBUG`

### `APP.CONNECT_MAX_RETRIES`

Maximum existing connect retry iterations; use a positive count. Does not apply to the manual Pair button or authorize uncertain WriteValue retries.

**Default:**

```json
2
```

**Values / validation:** signed platform-sized integer (-sys.maxsize-1..sys.maxsize); a total loop-iteration count, so 0 or negative runs the automatic connect loops zero times (manual pairing is unaffected).

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_MAX_RETRIES` (CLI `--bluetooth-connection-attempt-connect-max-retries`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_CONNECT_MAX_RETRIES`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-connect-max-retries`
- **Environment:** `ASHA_APP_CONNECT_MAX_RETRIES`

### `APP.MAIN_LOOP_TICK`

Seconds between main application housekeeping ticks; not GTK's event-loop polling interval.

**Default:**

```json
0.5
```

**Values / validation:** number; minimum 0.01; maximum 30.0.

- **Canonical name:** `RUNTIME.PROCESS.MAIN_LOOP_TICK` (CLI `--runtime-process-main-loop-tick`, ENV `ASHA_RUNTIME_PROCESS_MAIN_LOOP_TICK`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-main-loop-tick`
- **Environment:** `ASHA_APP_MAIN_LOOP_TICK`

### `APP.JOIN_TIMEOUT`

RESERVED/UNWIRED: no general application join consumer. Named service join timeouts remain independent.

**Default:**

```json
2.0
```

**Values / validation:** number.

- **Canonical name:** `RUNTIME.SHUTDOWN.JOIN_TIMEOUT` (CLI `--runtime-shutdown-join-timeout`, ENV `ASHA_RUNTIME_SHUTDOWN_JOIN_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-join-timeout`
- **Environment:** `ASHA_APP_JOIN_TIMEOUT`

### `APP.PAIR_TRUST_ALL`

Automatic Pair/Trust of devices admitted by name. True: after a matching device connects, pair it unless paired/bonded and set Trusted unless trusted, and --manual-pairing submits Pair for unbonded devices. False: no automatic Pair and no Trusted=true (--manual-pairing submits Connect instead); connection and discovery are otherwise unchanged, so pair a new device yourself first. Names are not identity: a nearby device can advertise a matching name; APP.PAIR_TRUST_MACS can limit True to listed MACs. The GTK manual Pair action is separate.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.PAIRING.HOUSEKEEPING.PAIR_TRUST_ALL` (CLI `--bluetooth-pairing-housekeeping-pair-trust-all`, ENV `ASHA_BLUETOOTH_PAIRING_HOUSEKEEPING_PAIR_TRUST_ALL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-pair-trust-all`
- **Environment:** `ASHA_APP_PAIR_TRUST_ALL`

### `APP.PAIR_TRUST_MACS`

Optional MAC allowlist for automatic Pair/Trust when PAIR_TRUST_ALL is true. Empty applies it to every admitted device (names are not identity: a nearby device can advertise a matching name); non-empty pairs/trusts only listed MACs after connect, and --manual-pairing submits Pair only for listed MACs. Other admitted devices still connect, without automatic Pair or Trusted=true.

> **Security note.** With the default empty list, any nearby device whose advertised name contains a configured device name is paired and marked Trusted in BlueZ when PAIR_TRUST_ALL is true. List your own devices' MAC addresses here (see `bluetoothctl devices`) so only they are trusted, or set PAIR_TRUST_ALL to false.

**Default:**

```json
[]
```

**Values / validation:** list of MAC strings XX:XX:XX:XX:XX:XX; case-insensitive; empty = no restriction.

- **Canonical name:** `BLUETOOTH.PAIRING.HOUSEKEEPING.PAIR_TRUST_MACS` (CLI `--bluetooth-pairing-housekeeping-pair-trust-macs`, ENV `ASHA_BLUETOOTH_PAIRING_HOUSEKEEPING_PAIR_TRUST_MACS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-pair-trust-macs`
- **Environment:** `ASHA_APP_PAIR_TRUST_MACS`

### `APP.REMOVE_ON_TIMEOUT`

True permits existing failed-connect removal cleanup where eligible; False preserves the BlueZ device object/bond. Removal is destructive and skipped during cancellation/shutdown.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.CONNECTION.REMOVAL.REMOVE_ON_TIMEOUT` (CLI `--bluetooth-connection-removal-remove-on-timeout`, ENV `ASHA_BLUETOOTH_CONNECTION_REMOVAL_REMOVE_ON_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-remove-on-timeout`
- **Environment:** `ASHA_APP_REMOVE_ON_TIMEOUT`

### `APP.PRIMARY_DEVICES`

Captured as a tuple in frozen `DeviceNameSettings` and scanner-owned inputs; session reconstruction required. Source/settings/context-list mutation does not refresh a running connector. Case-sensitive substring rules and role precedence remain unchanged.

List of configured primary device match entries, not characteristic UUIDs. The canonical nested JSON location is `APP.SESSION.DEVICES.PRIMARY_DEVICES`. Each entry is either an advertised-name fragment (case-sensitive substring match) or an exact Bluetooth MAC address (case-insensitive; first-run GUI setup saves selected identities as MAC addresses). Name/MAC matching is discovery policy, not proof of a stable Bluetooth identity. Legacy `APP.PRIMARY_DEVICES` JSON spelling remains accepted as a compatibility alias. Copied into frozen DeviceNameSettings for manager/connector; scanner and controller recovery guard hold independent immutable tuples. Session reconstruction.

**Default:**

```json
[]
```

**Values / validation:** list of strings; name entries remain case-sensitive substring matches; exact MAC entries match case-insensitively.

- **Canonical name:** `APP.SESSION.DEVICES.PRIMARY_DEVICES` (CLI `--app-session-devices-primary-devices`, ENV `ASHA_APP_SESSION_DEVICES_PRIMARY_DEVICES`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-primary-devices`
- **Environment:** `ASHA_APP_PRIMARY_DEVICES`

### `APP.SECONDARY_DEVICES`

Captured as a tuple in frozen `DeviceNameSettings` and scanner-owned inputs; session reconstruction required. Source/settings/context-list mutation does not refresh a running connector. Case-sensitive substring rules and role precedence remain unchanged.

List of configured secondary device match entries at the canonical nested JSON location `APP.SESSION.DEVICES.SECONDARY_DEVICES`; global/secondary caps and role filters still apply. Name-fragment entries use the same case-sensitive substring semantics as primary; exact MAC entries match case-insensitively. Legacy `APP.SECONDARY_DEVICES` JSON spelling remains accepted. Copied into frozen DeviceNameSettings; scanner owns a tuple. Session reconstruction; empty list is authoritative.

**Default:**

```json
[]
```

**Values / validation:** list of strings; name entries remain case-sensitive substring matches; exact MAC entries match case-insensitively.

- **Canonical name:** `APP.SESSION.DEVICES.SECONDARY_DEVICES` (CLI `--app-session-devices-secondary-devices`, ENV `ASHA_APP_SESSION_DEVICES_SECONDARY_DEVICES`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-secondary-devices`
- **Environment:** `ASHA_APP_SECONDARY_DEVICES`

### `APP.POLL_DEVICES_ENABLED`

True enables all scanner-owned automatic discovery and dispatch. False disables native discovery startup, known-device enumeration, scan-line workers and automatic callbacks. Manual controls remain independent. Captured at construction; session reconstruction required. Scope explicitly chosen by the user.

**Now operational; scope explicitly selected by the user.** False disables all
scanner-owned automatic discovery and dispatch: native discovery startup, known-device
enumeration, scan subprocess workers and device callbacks. Manual controls remain
independent. This is not a global health/reconnect/GATT/advertising switch.

Captured as frozen `ScannerSettings.poll_devices_enabled`; session reconstruction
required. A disabled scanner also avoids native stop-discovery on cleanup so it does
not stop manual discovery. The shared backend remains available. Default True is
unchanged; previously ignored False now disables the selected scope.

**Default:** `true`

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.DISCOVERY.SCAN.POLL_DEVICES_ENABLED` (CLI `--bluetooth-discovery-scan-poll-devices-enabled`, ENV `ASHA_BLUETOOTH_DISCOVERY_SCAN_POLL_DEVICES_ENABLED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-poll-devices-enabled` / `--no-app-poll-devices-enabled`
- **Environment:** `ASHA_APP_POLL_DEVICES_ENABLED` (default namespace)
- **Validation:** boolean through existing resolver and frozen scanner profile

### `APP.SECONDARY_MAX_CONNECTIONS`

Secondary cap when single-device mode is off; 0 removes the secondary-specific cap, NOT global MAX_DEVICES.

**Default:**

```json
0
```

**Values / validation:** integer; minimum 0; maximum 16.

- **Canonical name:** `APP.SESSION.DEVICES.SECONDARY_MAX_CONNECTIONS` (CLI `--app-session-devices-secondary-max-connections`, ENV `ASHA_APP_SESSION_DEVICES_SECONDARY_MAX_CONNECTIONS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-secondary-max-connections`
- **Environment:** `ASHA_APP_SECONDARY_MAX_CONNECTIONS`

### `APP.SECONDARY_SINGLE_DEVICE_MODE`

True uses SECONDARY_SINGLE_DEVICE_MAX as the secondary cap; False uses SECONDARY_MAX_CONNECTIONS.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `APP.SESSION.DEVICES.SECONDARY_SINGLE_DEVICE_MODE` (CLI `--app-session-devices-secondary-single-device-mode`, ENV `ASHA_APP_SESSION_DEVICES_SECONDARY_SINGLE_DEVICE_MODE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-secondary-single-device-mode`
- **Environment:** `ASHA_APP_SECONDARY_SINGLE_DEVICE_MODE`

### `APP.ALLOW_MAC_REPLACEMENT`

True allows existing tracked-device replacement logic when a matching device changes address; False disables that policy. Not arbitrary MAC guessing or identity migration.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.ALLOW_MAC_REPLACEMENT` (CLI `--bluetooth-connection-attempt-allow-mac-replacement`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_ALLOW_MAC_REPLACEMENT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-allow-mac-replacement`
- **Environment:** `ASHA_APP_ALLOW_MAC_REPLACEMENT`

### `APP.USE_DAEMON_THREADS`

Daemon choice for explicit application workers, including GTK/GLib loop hosts. False keeps Python alive until these workers finish. Watchdog remains daemon-only; executor and library-internal threads are unchanged. Cached at construction; requires session reconstruction.

Controls explicitly created application workers, including GTK/GLib loop hosts.
Cached frozen policy; **session restart/reconstruction required**, not live refresh.
True preserves the historical daemon behavior. False makes covered workers non-daemon
and can keep Python alive until they finish; blocked work is not forcibly interrupted.
The shutdown watchdog stays daemon-only, and its force-exit behavior is unchanged.
Standard-library executor workers and library-internal threads are not controlled.

Covered workers: lock flush, audio monitor, async/health/connection monitors, scanner
producers, ASHA reader and per-device GATT sequence, GTK host/UI-restart helper,
GLib host and native D-Bus request worker. This is daemon selection, not certification
of complete global thread ownership or graceful shutdown. Standalone constructors
accept an optional ThreadSettings profile; omission preserves True. DBusBackend can
resolve the profile from its config; bootstrap instead passes the shared snapshot.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `RUNTIME.PROCESS.USE_DAEMON_THREADS` (CLI `--runtime-process-use-daemon-threads`, ENV `ASHA_RUNTIME_PROCESS_USE_DAEMON_THREADS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-use-daemon-threads`
- **Environment:** `ASHA_APP_USE_DAEMON_THREADS`

### `APP.EXIT_CODE_LOCK_FAILED`

Exit status when single-instance lock acquisition fails; not proof the other instance is malfunctioning.

**Default:**

```json
2
```

**Values / validation:** integer 0..255.

- **Canonical name:** `RUNTIME.PROCESS.EXIT_CODE_LOCK_FAILED` (CLI `--runtime-process-exit-code-lock-failed`, ENV `ASHA_RUNTIME_PROCESS_EXIT_CODE_LOCK_FAILED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-exit-code-lock-failed`
- **Environment:** `ASHA_APP_EXIT_CODE_LOCK_FAILED`

### `APP.EXIT_CODE_NO_DEVICES`

Retained registered compatibility exit code (default 3). Recoverable first-run/empty-config startup no longer exits with this code: a missing default config is generated and headless/GTK startup continues with `[FIRST-RUN]` diagnostics (or GTK setup). Malformed existing configs still fail with `APP.EXIT_CODE_CONFIG_ERROR`; an empty discovery result never triggers an exit. Exact integer 0..255.

Registered exit-status compatibility setting from the historical no-device startup guard. The Rust runtime removed that recoverable exit path so first-run users reach setup or CLI-only startup; the option remains accepted/validated with default 3.

**Default:**

```json
3
```

**Values / validation:** exact integer 0..255.

- **Canonical name:** `RUNTIME.PROCESS.EXIT_CODE_NO_DEVICES` (CLI `--runtime-process-exit-code-no-devices`, ENV `ASHA_RUNTIME_PROCESS_EXIT_CODE_NO_DEVICES`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-exit-code-no-devices`
- **Environment:** `ASHA_APP_EXIT_CODE_NO_DEVICES`

### `APP.EXIT_CODE_SUCCESS`

Exit status for normal successful completion/shutdown, conventionally 0.

**Default:**

```json
0
```

**Values / validation:** integer 0..255.

- **Canonical name:** `RUNTIME.PROCESS.EXIT_CODE_SUCCESS` (CLI `--runtime-process-exit-code-success`, ENV `ASHA_RUNTIME_PROCESS_EXIT_CODE_SUCCESS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-exit-code-success`
- **Environment:** `ASHA_APP_EXIT_CODE_SUCCESS`

### `APP.EXIT_CODE_CONFIG_ERROR`

Exit status when configuration cannot be loaded/validated and when --enable-bluetooth startup fails. Before the file is read only CLI/ENV can set it; afterwards the full configuration. A missing, unconvertible or out-of-range value falls back to 4 (the invalid value itself is reported), so a configuration error never exits 0. Direct regex-parser construction keeps 4. Session restart.

Exit status when configuration cannot be loaded/validated, conventionally nonzero.

**Default:**

```json
4
```

**Values / validation:** integer; minimum 1; maximum 255.

- **Canonical name:** `RUNTIME.PROCESS.EXIT_CODE_CONFIG_ERROR` (CLI `--runtime-process-exit-code-config-error`, ENV `ASHA_RUNTIME_PROCESS_EXIT_CODE_CONFIG_ERROR`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-exit-code-config-error`
- **Environment:** `ASHA_APP_EXIT_CODE_CONFIG_ERROR`

### `APP.CLEAN_STATE`

True suppresses the automatic STREAMING-triggered GATT one-shot; False allows it subject to other gates. Does NOT mean erase configuration, bonds or all saved state. Frozen SessionModeSettings; session restart.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `APP.SESSION.MODE.CLEAN_STATE` (CLI `--app-session-mode-clean-state`, ENV `ASHA_APP_SESSION_MODE_CLEAN_STATE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-clean-state`
- **Environment:** `ASHA_APP_CLEAN_STATE`

### `APP.PAIR_MODE`

True selects the application's pairing/discoverability setup path; False uses normal setup. Separate from an individual GTK manual Pair request. bluetoothctl backend: initialization runs BT.PAIR_INIT_COMMANDS instead of BT.NORMAL_AGENT_CMD. With BT.USE_DBUS=True initialization returns before these commands, so it has no effect. Session restart.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `APP.SESSION.MODE.PAIR_MODE` (CLI `--app-session-mode-pair-mode`, ENV `ASHA_APP_SESSION_MODE_PAIR_MODE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-pair-mode`
- **Environment:** `ASHA_APP_PAIR_MODE`

### `APP.DISABLE_ADVERTISEMENT`

True suppresses the application's LE advertisement; False permits registration when supported, at start and when discovery resumes after controller recovery. Does not disable ordinary device scanning. Session restart.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `APP.SESSION.MODE.DISABLE_ADVERTISEMENT` (CLI `--app-session-mode-disable-advertisement`, ENV `ASHA_APP_SESSION_MODE_DISABLE_ADVERTISEMENT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-disable-advertisement`
- **Environment:** `ASHA_APP_DISABLE_ADVERTISEMENT`

### `APP.RESET_ON_FAILURE`

True: a failed primary connect attempt before ASHA has started requests an application restart (not an adapter reset); False never does. Distinct from threshold-driven CONTROLLER rfkill cycling. Session restart.

True allows the existing failed-primary/pre-ASHA reset policy; False disables that reset policy. Distinct from threshold-driven CONTROLLER rfkill cycling.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `APP.SESSION.MODE.RESET_ON_FAILURE` (CLI `--app-session-mode-reset-on-failure`, ENV `ASHA_APP_SESSION_MODE_RESET_ON_FAILURE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-reset-on-failure`
- **Environment:** `ASHA_APP_RESET_ON_FAILURE`

### `APP.ENABLE_BLUETOOTH`

True runs the one-time Bluetooth enable step at startup, the same as the --enable-bluetooth switch. With DBUS.AGENT true it prepares the OS before logging starts (bluetooth service, rfkill soft block) and powers the adapter on after Agent1 registration; with DBUS.AGENT false it runs the explicit enable and adapter-readiness check. It may start the bluetooth service and, only after a permission error, rerun a STARTUP helper as `sudo -- <argv>`. A failure exits with APP.EXIT_CODE_CONFIG_ERROR. False (default) does none of this. --enable-bluetooth sets True from the command line. Session restart.

Setting this to true in your config file replaces typing `--enable-bluetooth` every time. The historical `--enable-bluetooth` switch still works and is an alias for `--app-enable-bluetooth`; `--no-app-enable-bluetooth` or `ASHA_APP_ENABLE_BLUETOOTH=false` turns a file value of true off for one run (normal ENV > CLI > file > default precedence). The helper commands and timeouts it uses are the `STARTUP.*` settings and `DBUS.STARTUP_TIMEOUT`.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `APP.SESSION.MODE.ENABLE_BLUETOOTH` (CLI `--app-session-mode-enable-bluetooth`, ENV `ASHA_APP_SESSION_MODE_ENABLE_BLUETOOTH`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-enable-bluetooth` (alias: `--enable-bluetooth`)
- **Environment:** `ASHA_APP_ENABLE_BLUETOOTH`

### `APP.MANUAL_PAIRING`

True wires the shared manual pairing workflow into the connection dispatch, the same as the `--manual-pairing` switch: before an attempt it waits `MANUAL_PAIR.INITIAL_DELAY`, then submits at most one Pair (for an unbonded device allowed by `APP.PAIR_TRUST_ALL` and `APP.PAIR_TRUST_MACS`) or Connect per address per session; existing bonds are kept, success requires the actual connected state, and an unresolved outcome fails closed for later attempts. The Rust runtime uses the native D-Bus manager only (the `BT.USE_DBUS=false` warning notes the bluetoothctl text backend is unavailable). False (default) uses the ordinary connect path. `--manual-pairing` sets True from the command line. The first-run GUI confirmation uses this same workflow. Session restart.

Setting this to true in your config file replaces typing `--manual-pairing` every time. The historical `--manual-pairing` switch still works and is an alias for `--app-manual-pairing`; `--no-app-manual-pairing` or `ASHA_APP_MANUAL_PAIRING=false` turns a file value of true off for one run. Delay, wire budget and known-outcome error lists are the `MANUAL_PAIR.*` / `DBUS.MANUAL_PAIR_*` settings.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `APP.SESSION.MODE.MANUAL_PAIRING` (CLI `--app-session-mode-manual-pairing`, ENV `ASHA_APP_SESSION_MODE_MANUAL_PAIRING`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-manual-pairing` (alias: `--manual-pairing`)
- **Environment:** `ASHA_APP_MANUAL_PAIRING`

### `APP.LOUDNESS`

True prefers configured class volume over remembered per-MAC volume on existing effective-volume paths; False permits per-device selection. Not a universal maximum-volume command. Resolved once for connector, GATT and reconnect; session restart.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `APP.SESSION.MODE.LOUDNESS` (CLI `--app-session-mode-loudness`, ENV `ASHA_APP_SESSION_MODE_LOUDNESS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-loudness`
- **Environment:** `ASHA_APP_LOUDNESS`

### `APP.PRIMARY_ONLY`

True restricts selection to primary role; False permits other roles subject to other flags. Avoid combining with SECONDARY_ONLY: when both are true secondary-only wins (decided once at startup). Session restart.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `APP.SESSION.MODE.PRIMARY_ONLY` (CLI `--app-session-mode-primary-only`, ENV `ASHA_APP_SESSION_MODE_PRIMARY_ONLY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-primary-only`
- **Environment:** `ASHA_APP_PRIMARY_ONLY`

### `APP.SECONDARY_ONLY`

True restricts selection to secondary role; False permits primary selection subject to other flags. Takes precedence if both role-only flags are true. Session restart.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `APP.SESSION.MODE.SECONDARY_ONLY` (CLI `--app-session-mode-secondary-only`, ENV `ASHA_APP_SESSION_MODE_SECONDARY_ONLY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-secondary-only`
- **Environment:** `ASHA_APP_SECONDARY_ONLY`

### `APP.RECONNECT`

True enables the application's existing primary-loss/ASHA-critical restart policy; False disables that policy. Secondary worker reconnection has its own RECONN.SECONDARY_ENABLED gate.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `APP.SESSION.MODE.RECONNECT` (CLI `--app-session-mode-reconnect`, ENV `ASHA_APP_SESSION_MODE_RECONNECT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-reconnect`
- **Environment:** `ASHA_APP_RECONNECT`

### `APP.DISCONNECT_ON_EXIT`

True disconnects devices at final exit (not a partial restart) by running BT.AGENT_OFF_CMD and BT.POWER_OFF_CMD, with the bluetoothctl backend or when DBUS.AGENT/DBUS.POWER_CONTROL enable the optional lifecycle. With BT.USE_DBUS=True and that lifecycle off it has no effect. Independent from Bluetooth-wide rfkill and ASHA child persistence. Session restart.

True requests device disconnection on application exit; False does not request it through this exit option. Independent from Bluetooth-wide rfkill and ASHA child persistence.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `APP.SESSION.MODE.DISCONNECT_ON_EXIT` (CLI `--app-session-mode-disconnect-on-exit`, ENV `ASHA_APP_SESSION_MODE_DISCONNECT_ON_EXIT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-disconnect-on-exit`
- **Environment:** `ASHA_APP_DISCONNECT_ON_EXIT`

### `APP.CONFIG_TMP_SUFFIX`

Temporary-file suffix used by atomic config saving; not the lock-state temporary suffix.

**Default:**

```json
".tmp"
```

**Values / validation:** string.

- **Canonical name:** `PERSISTENCE.SAVE.CONFIG_TMP_SUFFIX` (CLI `--persistence-save-config-tmp-suffix`, ENV `ASHA_PERSISTENCE_SAVE_CONFIG_TMP_SUFFIX`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-config-tmp-suffix`
- **Environment:** `ASHA_APP_CONFIG_TMP_SUFFIX`

### `APP.JSON_INDENT`

Number of spaces used for saved configuration JSON indentation; affects readability, not runtime setting semantics.

**Default:**

```json
2
```

**Values / validation:** integer.

- **Canonical name:** `PERSISTENCE.SAVE.JSON_INDENT` (CLI `--persistence-save-json-indent`, ENV `ASHA_PERSISTENCE_SAVE_JSON_INDENT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-json-indent`
- **Environment:** `ASHA_APP_JSON_INDENT`

### `APP.SUPPRESS_RESTART_DURING_PARTIAL_RESTART`

True suppresses recursive ASHA restart handling while partial restart is already active; False removes that suppression guard.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `ASHA.SINK.LIFECYCLE.SUPPRESS_RESTART_DURING_PARTIAL_RESTART` (CLI `--asha-sink-lifecycle-suppress-restart-during-partial-restart`, ENV `ASHA_ASHA_SINK_LIFECYCLE_SUPPRESS_RESTART_DURING_PARTIAL_RESTART`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-suppress-restart-during-partial-restart`
- **Environment:** `ASHA_APP_SUPPRESS_RESTART_DURING_PARTIAL_RESTART`

### `APP.RECONNECT_POOL_MAX_WORKERS`

Secondary reconnect executor worker count; positive integer, independent from foreground connection workers.

**Default:**

```json
4
```

**Values / validation:** integer 1..sys.maxsize.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.RECONNECT_POOL_MAX_WORKERS` (CLI `--bluetooth-connection-attempt-reconnect-pool-max-workers`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_RECONNECT_POOL_MAX_WORKERS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-reconnect-pool-max-workers`
- **Environment:** `ASHA_APP_RECONNECT_POOL_MAX_WORKERS`

### `APP.MAX_CONCURRENT_CONNECT_ATTEMPTS`

Maximum simultaneously admitted connection attempts, enforced by the connection semaphore; distinct from total connected-device capacity.

**Default:**

```json
2
```

**Values / validation:** integer; minimum 1; maximum 32.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.MAX_CONCURRENT_CONNECT_ATTEMPTS` (CLI `--bluetooth-connection-attempt-max-concurrent-connect-attempts`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_MAX_CONCURRENT_CONNECT_ATTEMPTS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-max-concurrent-connect-attempts`
- **Environment:** `ASHA_APP_MAX_CONCURRENT_CONNECT_ATTEMPTS`

### `APP.CONNECT_FAILURE_COOLDOWN`

Seconds to defer another attempt for an address after its failure threshold is reached; 0 removes this cooldown interval.

**Default:**

```json
30.0
```

**Values / validation:** finite number up to threading.TIMEOUT_MAX; negative values act as 0.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_FAILURE_COOLDOWN` (CLI `--bluetooth-connection-attempt-connect-failure-cooldown`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_CONNECT_FAILURE_COOLDOWN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-connect-failure-cooldown`
- **Environment:** `ASHA_APP_CONNECT_FAILURE_COOLDOWN`

### `APP.CONNECT_WORKER_POOL_SIZE`

Captured in frozen `ScannerSettings.connect_worker_pool_size`; validated before pool/process creation and consumed by real scanner tests. Session reconstruction required, not scanner stop/start. See workspace CONFIGURATION.md for exact bounds, zero values and remaining scanner lifecycle limits.

Worker count for connection tasks; semaphore and device-slot limits still constrain concurrency.

**Default:**

```json
4
```

**Values / validation:** integer; minimum 1; maximum 64.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_WORKER_POOL_SIZE` (CLI `--bluetooth-connection-attempt-connect-worker-pool-size`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_CONNECT_WORKER_POOL_SIZE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-connect-worker-pool-size`
- **Environment:** `ASHA_APP_CONNECT_WORKER_POOL_SIZE`

### `APP.SCAN_THREAD_JOIN_TIMEOUT`

Captured in frozen `ScannerSettings.join_timeout`; validated before pool/process creation and consumed by real scanner tests. Session reconstruction required, not scanner stop/start. See workspace CONFIGURATION.md for exact bounds, zero values and remaining scanner lifecycle limits.

Seconds to wait for scanner threads on stop; separate from the scan subprocess wait budget.

**Default:**

```json
5.0
```

**Values / validation:** number 0..threading.TIMEOUT_MAX.

- **Canonical name:** `BLUETOOTH.DISCOVERY.SCAN.SCAN_THREAD_JOIN_TIMEOUT` (CLI `--bluetooth-discovery-scan-scan-thread-join-timeout`, ENV `ASHA_BLUETOOTH_DISCOVERY_SCAN_SCAN_THREAD_JOIN_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-scan-thread-join-timeout`
- **Environment:** `ASHA_APP_SCAN_THREAD_JOIN_TIMEOUT`

### `APP.READER_THREAD_JOIN_TIMEOUT`

Seconds for a bounded ASHA output-reader join; timeout does not prove the reader has exited or final state is quiescent.

**Default:**

```json
2.0
```

**Values / validation:** number 0..threading.TIMEOUT_MAX.

- **Canonical name:** `ASHA.SINK.PROCESS.READER_THREAD_JOIN_TIMEOUT` (CLI `--asha-sink-process-reader-thread-join-timeout`, ENV `ASHA_ASHA_SINK_PROCESS_READER_THREAD_JOIN_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-reader-thread-join-timeout`
- **Environment:** `ASHA_APP_READER_THREAD_JOIN_TIMEOUT`

### `APP.PARSER_MAX_BUF_SIZE`

ASHA input byte threshold checked after appending a chunk. Overflow keeps the trailing ceil(limit/2) bytes and clears pending two-line state. Data/partial characters can be discarded; this is not a peak allocation bound.

Positive integer byte threshold captured in `AshaParserSettings.max_buf_size`.
After appending a chunk, overflow retains trailing `ceil(limit/2)` bytes and
clears pending two-line state. This is lossy, not a peak-allocation bound. The
encoded delimiter must fit in the retained tail. Fractional values are rejected.
Session reconstruction required; no hot refresh.

**Default:** `65536`

**Values / validation:** positive platform-sized integer; encoded delimiter must fit retained tail.

- **Canonical name:** `ASHA.SINK.PARSER.PARSER_MAX_BUF_SIZE` (CLI `--asha-sink-parser-parser-max-buf-size`, ENV `ASHA_ASHA_SINK_PARSER_PARSER_MAX_BUF_SIZE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-parser-max-buf-size`
- **Environment:** `ASHA_APP_PARSER_MAX_BUF_SIZE`

### `APP.PROCESSED_TTL`

Captured in frozen `ScannerSettings.processed_ttl`; validated before pool/process creation and consumed by real scanner tests. Session reconstruction required, not scanner stop/start. See workspace CONFIGURATION.md for exact bounds, zero values and remaining scanner lifecycle limits.

Seconds before scanner processed-address entries expire; 0 keeps them until explicit clearing/size eviction rather than time expiration.

**Default:**

```json
0.0
```

**Values / validation:** number 0..threading.TIMEOUT_MAX.

- **Canonical name:** `BLUETOOTH.DISCOVERY.SCAN.PROCESSED_TTL` (CLI `--bluetooth-discovery-scan-processed-ttl`, ENV `ASHA_BLUETOOTH_DISCOVERY_SCAN_PROCESSED_TTL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-processed-ttl`
- **Environment:** `ASHA_APP_PROCESSED_TTL`

### `APP.SETCAP_TIMEOUT`

Seconds allowed for the optional setcap subprocess; applies only when capabilities setup is requested.

**Default:**

```json
10.0
```

**Values / validation:** number 0..threading.TIMEOUT_MAX.

- **Canonical name:** `ASHA.SINK.BUILD.SETCAP_TIMEOUT` (CLI `--asha-sink-build-setcap-timeout`, ENV `ASHA_ASHA_SINK_BUILD_SETCAP_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-setcap-timeout`
- **Environment:** `ASHA_APP_SETCAP_TIMEOUT`

### `APP.SAVE_CONFIG_COOLDOWN`

Seconds between successful recurring automatic JSON saves; 0 disables throttling. Suppressed saves are not timer-queued. Explicit apply/reset and final saves bypass cooldown, subject to persistence gates.

**Default:**

```json
1.0
```

**Values / validation:** number 0..threading.TIMEOUT_MAX.

- **Canonical name:** `PERSISTENCE.SAVE.SAVE_CONFIG_COOLDOWN` (CLI `--persistence-save-save-config-cooldown`, ENV `ASHA_PERSISTENCE_SAVE_SAVE_CONFIG_COOLDOWN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-save-config-cooldown`
- **Environment:** `ASHA_APP_SAVE_CONFIG_COOLDOWN`

### `APP.HEALTH_CHECK_INTERVAL`

Captured seconds between internal health-report checks. Zero/negative disables this service (historical behavior). Positive intervals wait before each pass; collection duration is additional. Not Bluetooth retries/discovery.

Frozen/copied `HealthMonitorSettings.interval`. Global preflight and direct capture
validate before worker resources. Session reconstruction required, no hot refresh.
See workspace `CONFIGURATION.md` for worker ownership and stop/restart semantics.
Nonpositive intervals preserve disable; zero join is nonblocking, not exit proof.
A join timeout retains the worker reference and refuses a replacement while alive.

**Default:** `30.0`

**Values / validation:** finite seconds -threading.TIMEOUT_MAX..threading.TIMEOUT_MAX (zero or negative disables); session reconstruction required.

- **Canonical name:** `RUNTIME.PROCESS.HEALTH_CHECK_INTERVAL` (CLI `--runtime-process-health-check-interval`, ENV `ASHA_RUNTIME_PROCESS_HEALTH_CHECK_INTERVAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-health-check-interval`
- **Environment:** `ASHA_APP_HEALTH_CHECK_INTERVAL` (default namespace)

### `APP.ENABLE_ASYNC_LOOP`

True uses the supplied shared asyncio service for compatible connection paths; False uses supported synchronous paths. Does not disable service creation/startup or request another GTK/GLib loop.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.ENABLE_ASYNC_LOOP` (CLI `--bluetooth-connection-attempt-enable-async-loop`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_ENABLE_ASYNC_LOOP`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-enable-async-loop`
- **Environment:** `ASHA_APP_ENABLE_ASYNC_LOOP`

### `APP.ASYNC_LOOP_JOIN_TIMEOUT`

Captured seconds allowed to join the shared asyncio worker. Zero is nonblocking; timeout detaches public handles but retains the retiring worker and refuses a replacement while it lives. Executor work is not forcibly killed.

Frozen `AsyncLoopSettings.join_timeout`, validated before resources. Session
reconstruction is required; loop restart does not refresh the manager's policy.
Finite nonnegative seconds up to `threading.TIMEOUT_MAX`; zero is nonblocking.
Public loop/thread handles detach on stop, but retiring ownership is retained on
timeout. Start refuses overlap while that worker remains alive. See workspace
`CONFIGURATION.md` for lifecycle semantics and executor/task-drain limitations.
A join timeout is not cancellation or proof of remote operation completion.

**Default:** `2.0`

**Values / validation:** finite nonnegative seconds <= threading.TIMEOUT_MAX; session reconstruction.

- **Canonical name:** `RUNTIME.SHUTDOWN.ASYNC_LOOP_JOIN_TIMEOUT` (CLI `--runtime-shutdown-async-loop-join-timeout`, ENV `ASHA_RUNTIME_SHUTDOWN_ASYNC_LOOP_JOIN_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-async-loop-join-timeout`
- **Environment:** `ASHA_APP_ASYNC_LOOP_JOIN_TIMEOUT` (default namespace)

### `APP.ASYNC_EXECUTOR_JOIN_TIMEOUT`

Captured seconds allowed for the shared asyncio loop's default-executor drain during loop teardown. A cancelled asyncio.to_thread coroutine leaves its blocking function running in an executor thread that cannot be interrupted; the drain waits for it, and without a bound the loop thread outlives APP.ASYNC_LOOP_JOIN_TIMEOUT ("remains owned") and close() is deferred past it. After the bound the drain is abandoned and the loop is closed anyway (close never waits); an abandoned thread still runs to completion and is joined at interpreter exit, so production teardown stays capped by the shutdown watchdog as before. 0 skips the drain entirely. Keep at or below APP.ASYNC_LOOP_JOIN_TIMEOUT so stop() can still join the loop thread; a very large value approximates the previous unbounded wait.

Frozen `AsyncLoopSettings.executor_join_timeout`, validated before resources; captured once at bootstrap construction next to `APP.ASYNC_LOOP_JOIN_TIMEOUT`.
Cancelling a coroutine that awaits `asyncio.to_thread(...)` does not stop the
blocking function: it keeps running in a default-executor thread that no public
API can interrupt. After the bound the drain is abandoned and the loop is closed
anyway (`close()` never waits); the abandoned thread still runs to completion and
is joined at interpreter exit, so production teardown stays capped by the shutdown
watchdog as before. Keep the value at or below `APP.ASYNC_LOOP_JOIN_TIMEOUT` so
`stop()` can still join the loop thread; a very large value approximates the
previous unbounded wait. A join timeout is not cancellation or proof that the
abandoned work finished.

**Default:**

```json
1.0
```

**Values / validation:** finite nonnegative seconds <= threading.TIMEOUT_MAX; session reconstruction.

- **Canonical name:** `RUNTIME.SHUTDOWN.ASYNC_EXECUTOR_JOIN_TIMEOUT` (CLI `--runtime-shutdown-async-executor-join-timeout`, ENV `ASHA_RUNTIME_SHUTDOWN_ASYNC_EXECUTOR_JOIN_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-async-executor-join-timeout`
- **Environment:** `ASHA_APP_ASYNC_EXECUTOR_JOIN_TIMEOUT` (default namespace)

### `APP.ASYNC_TASK_CANCEL_DRAIN_TIMEOUT`

Captured seconds allowed, during shared asyncio loop teardown, for tasks that outlived run_forever() to finish after their cancellation is delivered. loop.stop() can leave a task pending with its wakeup queued behind the stop callback; closing the loop there strands the task and its later collection logs "Task was destroyed but it is pending!". The drain cancels the stragglers and re-runs the loop within this bound so cancellations land; it needs no executor progress (an awaited executor future cancels directly), so the wait returns as soon as the tasks end. Tasks still pending after the bound are detached with their destroy-pending log suppressed. 0 skips the drain entirely. Keep the combined teardown budget (ASYNC_EXECUTOR_JOIN_TIMEOUT plus this) at or below APP.ASYNC_LOOP_JOIN_TIMEOUT.

Frozen `AsyncLoopSettings.task_cancel_drain_timeout`, validated before resources; captured once at bootstrap construction next to `APP.ASYNC_EXECUTOR_JOIN_TIMEOUT`.
The drain runs after the default-executor drain and before `close()`. Tasks
that finished during the executor drain have their exceptions retrieved so
nothing is reported as unretrieved; a task still pending at the bound is
genuinely unfinishable (it shields an await or swallows `CancelledError`),
so its `Task.__del__` destroy-pending announcement is suppressed and the
detachment is logged once with the count instead. The bound is a worst case:
when every straggler ends early the wait returns immediately, so healthy
teardowns gain no delay.

**Default:**

```json
0.5
```

**Values / validation:** finite nonnegative seconds <= threading.TIMEOUT_MAX; session reconstruction.

- **Canonical name:** `RUNTIME.SHUTDOWN.ASYNC_TASK_CANCEL_DRAIN_TIMEOUT` (CLI `--runtime-shutdown-async-task-cancel-drain-timeout`, ENV `ASHA_RUNTIME_SHUTDOWN_ASYNC_TASK_CANCEL_DRAIN_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-async-task-cancel-drain-timeout`
- **Environment:** `ASHA_APP_ASYNC_TASK_CANCEL_DRAIN_TIMEOUT` (default namespace)

### `APP.ASHA_MONITOR_SELECT_TIMEOUT`

Seconds per select() wait in the running ASHA reader; wakeup fd/stop checks provide responsiveness. Separate from startup-reader ASHA.SELECT_TIMEOUT.

**Default:**

```json
0.5
```

**Values / validation:** number > 0 up to threading.TIMEOUT_MAX.

- **Canonical name:** `ASHA.SINK.PROCESS.ASHA_MONITOR_SELECT_TIMEOUT` (CLI `--asha-sink-process-asha-monitor-select-timeout`, ENV `ASHA_ASHA_SINK_PROCESS_ASHA_MONITOR_SELECT_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-asha-monitor-select-timeout`
- **Environment:** `ASHA_APP_ASHA_MONITOR_SELECT_TIMEOUT`

### `APP.ASHA_MONITOR_READ_BUF_SIZE`

Bytes per os.read of the running ASHA output reader/drain and its wakeup pipe; use a positive practical size. Separate from ASHA.READ_BUF_SIZE used by the startup PTY marker reader.

**Default:**

```json
4096
```

**Values / validation:** integer 1..sys.maxsize.

- **Canonical name:** `ASHA.SINK.PROCESS.ASHA_MONITOR_READ_BUF_SIZE` (CLI `--asha-sink-process-asha-monitor-read-buf-size`, ENV `ASHA_ASHA_SINK_PROCESS_ASHA_MONITOR_READ_BUF_SIZE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-asha-monitor-read-buf-size`
- **Environment:** `ASHA_APP_ASHA_MONITOR_READ_BUF_SIZE`

### `APP.ASHA_MONITOR_LIFECYCLE_JOIN_TIMEOUT`

Seconds allowed for the ASHA monitor's lifecycle worker join; separate from its output-reader join.

**Default:**

```json
5.0
```

**Values / validation:** number 0..threading.TIMEOUT_MAX.

- **Canonical name:** `ASHA.SINK.PROCESS.ASHA_MONITOR_LIFECYCLE_JOIN_TIMEOUT` (CLI `--asha-sink-process-asha-monitor-lifecycle-join-timeout`, ENV `ASHA_ASHA_SINK_PROCESS_ASHA_MONITOR_LIFECYCLE_JOIN_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-asha-monitor-lifecycle-join-timeout`
- **Environment:** `ASHA_APP_ASHA_MONITOR_LIFECYCLE_JOIN_TIMEOUT`

### `APP.SCANNER_MAX_PROCESSED_SIZE`

Captured in frozen `ScannerSettings.max_processed_size`; validated before pool/process creation and consumed by real scanner tests. Session reconstruction required, not scanner stop/start. See workspace CONFIGURATION.md for exact bounds, zero values and remaining scanner lifecycle limits.

Maximum scanner processed-address bookkeeping entries; bounded eviction is separate from PROCESSED_TTL.

**Default:**

```json
1000
```

**Values / validation:** integer 0..sys.maxsize.

- **Canonical name:** `BLUETOOTH.DISCOVERY.SCAN.SCANNER_MAX_PROCESSED_SIZE` (CLI `--bluetooth-discovery-scan-scanner-max-processed-size`, ENV `ASHA_BLUETOOTH_DISCOVERY_SCAN_SCANNER_MAX_PROCESSED_SIZE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-scanner-max-processed-size`
- **Environment:** `ASHA_APP_SCANNER_MAX_PROCESSED_SIZE`

### `APP.SCANNER_SELECT_TIMEOUT`

Captured in frozen `ScannerSettings.select_timeout`; validated before pool/process creation and consumed by real scanner tests. Session reconstruction required, not scanner stop/start. See workspace CONFIGURATION.md for exact bounds, zero values and remaining scanner lifecycle limits.

Seconds per select() wait for scan-process output; affects cancellation responsiveness, not BlueZ discovery duration.

**Default:**

```json
0.5
```

**Values / validation:** number > 0 up to threading.TIMEOUT_MAX.

- **Canonical name:** `BLUETOOTH.DISCOVERY.SCAN.SCANNER_SELECT_TIMEOUT` (CLI `--bluetooth-discovery-scan-scanner-select-timeout`, ENV `ASHA_BLUETOOTH_DISCOVERY_SCAN_SCANNER_SELECT_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-scanner-select-timeout`
- **Environment:** `ASHA_APP_SCANNER_SELECT_TIMEOUT`

### `APP.SCANNER_READ_BUF_SIZE`

Captured in frozen `ScannerSettings.read_buf_size`; validated before pool/process creation and consumed by real scanner tests. Session reconstruction required, not scanner stop/start. See workspace CONFIGURATION.md for exact bounds, zero values and remaining scanner lifecycle limits.

Bytes read per scan-output chunk; use a positive practical integer. Not an ASHA audio buffer.

**Default:**

```json
4096
```

**Values / validation:** integer 1..sys.maxsize.

- **Canonical name:** `BLUETOOTH.DISCOVERY.SCAN.SCANNER_READ_BUF_SIZE` (CLI `--bluetooth-discovery-scan-scanner-read-buf-size`, ENV `ASHA_BLUETOOTH_DISCOVERY_SCAN_SCANNER_READ_BUF_SIZE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-scanner-read-buf-size`
- **Environment:** `ASHA_APP_SCANNER_READ_BUF_SIZE`

### `APP.SCANNER_PROC_WAIT_TIMEOUT`

Captured in frozen `ScannerSettings.proc_wait_timeout`; validated before pool/process creation and consumed by real scanner tests. Session reconstruction required, not scanner stop/start. See workspace CONFIGURATION.md for exact bounds, zero values and remaining scanner lifecycle limits.

Seconds to wait for owned scan subprocess termination; not the scanner-thread join timeout.

**Default:**

```json
2.0
```

**Values / validation:** number 0..threading.TIMEOUT_MAX.

- **Canonical name:** `BLUETOOTH.DISCOVERY.SCAN.SCANNER_PROC_WAIT_TIMEOUT` (CLI `--bluetooth-discovery-scan-scanner-proc-wait-timeout`, ENV `ASHA_BLUETOOTH_DISCOVERY_SCAN_SCANNER_PROC_WAIT_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-scanner-proc-wait-timeout`
- **Environment:** `ASHA_APP_SCANNER_PROC_WAIT_TIMEOUT`

### `APP.CONNECT_SEMAPHORE_TIMEOUT`

Seconds allowed to wait for an available connection-attempt semaphore slot.

**Default:**

```json
5.0
```

**Values / validation:** number 0..threading.TIMEOUT_MAX.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_SEMAPHORE_TIMEOUT` (CLI `--bluetooth-connection-attempt-connect-semaphore-timeout`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_CONNECT_SEMAPHORE_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-connect-semaphore-timeout`
- **Environment:** `ASHA_APP_CONNECT_SEMAPHORE_TIMEOUT`

### `APP.CONNECT_ASYNC_TIMEOUT_BUFFER`

Extra seconds added to the outer wait on an asynchronous connect future; not extra on-air retry time.

**Default:**

```json
2.0
```

**Values / validation:** number 0..threading.TIMEOUT_MAX; APP.CONNECT_ATTEMPT_TIMEOUT + this buffer must also stay within threading.TIMEOUT_MAX.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_ASYNC_TIMEOUT_BUFFER` (CLI `--bluetooth-connection-attempt-connect-async-timeout-buffer`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_CONNECT_ASYNC_TIMEOUT_BUFFER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-connect-async-timeout-buffer`
- **Environment:** `ASHA_APP_CONNECT_ASYNC_TIMEOUT_BUFFER`

### `APP.HEALTH_JOIN_TIMEOUT`

Captured seconds allowed to join the internal health worker. Zero is nonblocking. Timeout retains worker ownership and refuses a replacement while it is alive; this budget cannot interrupt an in-progress health collection callback.

Frozen/copied `HealthMonitorSettings.join_timeout`. Global preflight and direct capture
validate before worker resources. Session reconstruction required, no hot refresh.
See workspace `CONFIGURATION.md` for worker ownership and stop/restart semantics.
Nonpositive intervals preserve disable; zero join is nonblocking, not exit proof.
A join timeout retains the worker reference and refuses a replacement while alive.

**Default:** `2.0`

**Values / validation:** finite nonnegative seconds <= threading.TIMEOUT_MAX; session reconstruction.

- **Canonical name:** `RUNTIME.PROCESS.HEALTH_JOIN_TIMEOUT` (CLI `--runtime-process-health-join-timeout`, ENV `ASHA_RUNTIME_PROCESS_HEALTH_JOIN_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-health-join-timeout`
- **Environment:** `ASHA_APP_HEALTH_JOIN_TIMEOUT` (default namespace)

### `APP.SHUTDOWN_JOIN_TIMEOUT`

RESERVED/STORED ONLY: application reads this value but owns no corresponding join to consume it. It is NOT a global shutdown deadline and does not fix final-save races.

**Default:**

```json
30.0
```

**Values / validation:** number.

- **Canonical name:** `RUNTIME.SHUTDOWN.SHUTDOWN_JOIN_TIMEOUT` (CLI `--runtime-shutdown-shutdown-join-timeout`, ENV `ASHA_RUNTIME_SHUTDOWN_SHUTDOWN_JOIN_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-shutdown-join-timeout`
- **Environment:** `ASHA_APP_SHUTDOWN_JOIN_TIMEOUT`

### `APP.SHUTDOWN_WATCHDOG_TIMEOUT`

Captured seconds for the separately armed shutdown watchdog before forced exit; finite nonpositive values preserve the disable behavior. Not an aggregate deadline covering cleanup before the watchdog is armed. Watchdog remains daemon-only. The forced-exit diagnostic on stderr is best-effort and bounded: a stalled diagnostic stream can delay the exit by at most 2 s (or half this timeout, whichever is smaller) but can never prevent it (SD-1). Frozen application policy; session reconstruction required.

**Default:**

```json
30.0
```

**Values / validation:** finite number <= threading.TIMEOUT_MAX.

- **Canonical name:** `RUNTIME.SHUTDOWN.SHUTDOWN_WATCHDOG_TIMEOUT` (CLI `--runtime-shutdown-shutdown-watchdog-timeout`, ENV `ASHA_RUNTIME_SHUTDOWN_SHUTDOWN_WATCHDOG_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-shutdown-watchdog-timeout`
- **Environment:** `ASHA_APP_SHUTDOWN_WATCHDOG_TIMEOUT`

### `APP.CONFIG_ENCODING`

Text codec for reading and saving the JSON configuration file. Like APP.CONFIG_PATH, the value used to read the file comes from ENV/CLI (a value inside the file cannot select how the file itself is read); saves use the resolved value.

**Default:**

```json
"utf-8"
```

**Values / validation:** Python text codec name; session restart required.

- **Canonical name:** `APP.PATHS.CONFIG_ENCODING` (CLI `--app-paths-config-encoding`, ENV `ASHA_APP_PATHS_CONFIG_ENCODING`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-config-encoding`
- **Environment:** `ASHA_APP_CONFIG_ENCODING`

### `APP.LANGUAGE`

Translation catalog language for the GUI and log funnel (empty string = English). Only the primary language subtag is honored; when unset, the desktop locale environment and ASHA_LANGUAGE fallback decide.

**Default:**

```json
""
```

**Values / validation:** string. Session restart required.

- **Canonical name:** `I18N.LANGUAGE` (CLI `--i18n-language`, ENV `ASHA_I18N_LANGUAGE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-language`
- **Environment:** `ASHA_APP_LANGUAGE`

### `APP.CONNECT_ADAPTER_WAIT_BUDGET_S`

Initial connect free-wait budget in seconds for a not-ready adapter; 0 waits as long as the adapter takes.

**Default:**

```json
120.0
```

**Values / validation:** number; minimum 0.0. Session restart required.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_ADAPTER_WAIT_BUDGET_S` (CLI `--bluetooth-connection-attempt-connect-adapter-wait-budget-s`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_CONNECT_ADAPTER_WAIT_BUDGET_S`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-connect-adapter-wait-budget-s`
- **Environment:** `ASHA_APP_CONNECT_ADAPTER_WAIT_BUDGET_S`

### `APP.CONNECT_IN_PROGRESS_FREE_RETRIES`

Free retries for an in-progress Connect on the initial connect; 0 is unbounded.

**Default:**

```json
3
```

**Values / validation:** integer; minimum 0. Session restart required.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_IN_PROGRESS_FREE_RETRIES` (CLI `--bluetooth-connection-attempt-connect-in-progress-free-retries`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_CONNECT_IN_PROGRESS_FREE_RETRIES`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-connect-in-progress-free-retries`
- **Environment:** `ASHA_APP_CONNECT_IN_PROGRESS_FREE_RETRIES`

### `APP.CONNECT_REFUSED_BACKOFF_MULTIPLIER`

Multiplier for the initial connect refusal backoff shape; 0 or 1 keeps the wait flat.

**Default:**

```json
1.5
```

**Values / validation:** number; minimum 0.0. Session restart required.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_REFUSED_BACKOFF_MULTIPLIER` (CLI `--bluetooth-connection-attempt-connect-refused-backoff-multiplier`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_CONNECT_REFUSED_BACKOFF_MULTIPLIER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-connect-refused-backoff-multiplier`
- **Environment:** `ASHA_APP_CONNECT_REFUSED_BACKOFF_MULTIPLIER`

### `APP.CONNECT_REFUSED_BACKOFF_CAP_X`

Cap multiple for the initial connect refusal backoff; 0 disables the cap.

**Default:**

```json
4.0
```

**Values / validation:** number; minimum 0.0. Session restart required.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.CONNECT_REFUSED_BACKOFF_CAP_X` (CLI `--bluetooth-connection-attempt-connect-refused-backoff-cap-x`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_CONNECT_REFUSED_BACKOFF_CAP_X`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-connect-refused-backoff-cap-x`
- **Environment:** `ASHA_APP_CONNECT_REFUSED_BACKOFF_CAP_X`

### `APP.DEVICE_LIFECYCLE_LOG`

Log the per-device lifecycle summary line whenever it changes.

**Default:**

```json
false
```

**Values / validation:** True / False. live changes apply without restart.

- **Canonical name:** `LOGGING.DIAGNOSTICS.DEVICE_LIFECYCLE` (CLI `--logging-diagnostics-device-lifecycle`, ENV `ASHA_LOGGING_DIAGNOSTICS_DEVICE_LIFECYCLE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-device-lifecycle-log`
- **Environment:** `ASHA_APP_DEVICE_LIFECYCLE_LOG`

### `APP.FIRST_ATTEMPT_NO_DELAY`

The first connection attempt skips the configured connect delay; later attempts keep the normal pacing.

**Default:**

```json
true
```

**Values / validation:** True / False. Session restart required.

- **Canonical name:** `BLUETOOTH.CONNECTION.ATTEMPT.FIRST_ATTEMPT_NO_DELAY` (CLI `--bluetooth-connection-attempt-first-attempt-no-delay`, ENV `ASHA_BLUETOOTH_CONNECTION_ATTEMPT_FIRST_ATTEMPT_NO_DELAY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--app-first-attempt-no-delay`
- **Environment:** `ASHA_APP_FIRST_ATTEMPT_NO_DELAY`


[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---


