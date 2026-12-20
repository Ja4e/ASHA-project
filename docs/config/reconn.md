# RECONN Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**21 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

Secondary reconnection; multiplicative, not additive backoff.

### `RECONN.SECONDARY_ENABLED`

True enables secondary-loss background reconnect management; False disables that policy. Also gates the connector's post-connect secondary GATT volume write. Independent from APP.RECONNECT primary/ASHA restart handling.

**Default:**

```json
true
```

**Values / validation:** True / False; session restart required.

- **Canonical name:** `BLUETOOTH.CONNECTION.RECONNECT.SECONDARY_ENABLED` (CLI `--bluetooth-connection-reconnect-secondary-enabled`, ENV `ASHA_BLUETOOTH_CONNECTION_RECONNECT_SECONDARY_ENABLED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--reconn-secondary-enabled`
- **Environment:** `ASHA_RECONN_SECONDARY_ENABLED`

### `RECONN.SECONDARY_MODE`

'constant' reuses INITIAL_DELAY; 'incremental' multiplies the previous delay by BACKOFF_MULTIPLIER and caps it. Other strings use INITIAL_DELAY * multiplier**attempts (also capped); 'exponential' is a descriptive choice for that branch, not a schema-enforced enum. Captured in frozen ReconnectBackoffSettings; capped exponential math avoids intermediate overflow. Session reconstruction.

**Default:**

```json
"incremental"
```

**Values / validation:** string.

- **Canonical name:** `BLUETOOTH.CONNECTION.RECONNECT.SECONDARY_MODE` (CLI `--bluetooth-connection-reconnect-secondary-mode`, ENV `ASHA_BLUETOOTH_CONNECTION_RECONNECT_SECONDARY_MODE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--reconn-secondary-mode`
- **Environment:** `ASHA_RECONN_SECONDARY_MODE`

### `RECONN.SECONDARY_INITIAL_DELAY`

Seconds waited before the first reconnect cycle and each constant-mode cycle; use a nonnegative duration.

**Default:**

```json
5.0
```

**Values / validation:** number 0..threading.TIMEOUT_MAX.

- **Canonical name:** `BLUETOOTH.CONNECTION.RECONNECT.SECONDARY_INITIAL_DELAY` (CLI `--bluetooth-connection-reconnect-secondary-initial-delay`, ENV `ASHA_BLUETOOTH_CONNECTION_RECONNECT_SECONDARY_INITIAL_DELAY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--reconn-secondary-initial-delay`
- **Environment:** `ASHA_RECONN_SECONDARY_INITIAL_DELAY`

### `RECONN.SECONDARY_MAX_DELAY`

Seconds ceiling applied when growing reconnect delays. The initial wait itself is INITIAL_DELAY; choose a cap at least that large.

**Default:**

```json
60.0
```

**Values / validation:** number 0..threading.TIMEOUT_MAX.

- **Canonical name:** `BLUETOOTH.CONNECTION.RECONNECT.SECONDARY_MAX_DELAY` (CLI `--bluetooth-connection-reconnect-secondary-max-delay`, ENV `ASHA_BLUETOOTH_CONNECTION_RECONNECT_SECONDARY_MAX_DELAY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--reconn-secondary-max-delay`
- **Environment:** `ASHA_RECONN_SECONDARY_MAX_DELAY`

### `RECONN.SECONDARY_MAX_ATTEMPTS`

Maximum outer reconnect cycles; 0 performs none, NOT unlimited. Each cycle may contain RETRY_ATTEMPTS inner tries.

**Default:**

```json
10
```

**Values / validation:** integer 0..sys.maxsize.

- **Canonical name:** `BLUETOOTH.CONNECTION.RECONNECT.SECONDARY_MAX_ATTEMPTS` (CLI `--bluetooth-connection-reconnect-secondary-max-attempts`, ENV `ASHA_BLUETOOTH_CONNECTION_RECONNECT_SECONDARY_MAX_ATTEMPTS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--reconn-secondary-max-attempts`
- **Environment:** `ASHA_RECONN_SECONDARY_MAX_ATTEMPTS`

### `RECONN.SECONDARY_BACKOFF_MULTIPLIER`

Factor multiplying reconnect delay in growing modes, not an additive number of seconds. Typically >=1; larger factors reach MAX_DELAY sooner.

**Default:**

```json
1.5
```

**Values / validation:** finite number >= 0.

- **Canonical name:** `BLUETOOTH.CONNECTION.RECONNECT.SECONDARY_BACKOFF_MULTIPLIER` (CLI `--bluetooth-connection-reconnect-secondary-backoff-multiplier`, ENV `ASHA_BLUETOOTH_CONNECTION_RECONNECT_SECONDARY_BACKOFF_MULTIPLIER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--reconn-secondary-backoff-multiplier`
- **Environment:** `ASHA_RECONN_SECONDARY_BACKOFF_MULTIPLIER`

### `RECONN.SECONDARY_RETRY_ATTEMPTS`

Inner connection tries within one secondary reconnect cycle; zero preserves no inner tries (not unlimited). Captured as an exact nonnegative integer. Separate from manual Pair and GATT write repetition.

**Default:**

```json
2
```

**Values / validation:** integer 0..sys.maxsize.

- **Canonical name:** `BLUETOOTH.CONNECTION.RECONNECT.SECONDARY_RETRY_ATTEMPTS` (CLI `--bluetooth-connection-reconnect-secondary-retry-attempts`, ENV `ASHA_BLUETOOTH_CONNECTION_RECONNECT_SECONDARY_RETRY_ATTEMPTS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--reconn-secondary-retry-attempts`
- **Environment:** `ASHA_RECONN_SECONDARY_RETRY_ATTEMPTS`

### `RECONN.APPLY_GATT_ON_RECONNECT`

True requests the configured secondary characteristic/value after a confirmed secondary reconnect; False skips that reconnect-time write. Not the GTK manual enable flag.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.CONNECTION.RECONNECT.APPLY_GATT_ON_RECONNECT` (CLI `--bluetooth-connection-reconnect-apply-gatt-on-reconnect`, ENV `ASHA_BLUETOOTH_CONNECTION_RECONNECT_APPLY_GATT_ON_RECONNECT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--reconn-apply-gatt-on-reconnect`
- **Environment:** `ASHA_RECONN_APPLY_GATT_ON_RECONNECT`

### `RECONN.PARTIAL_RESTART_CLEAR_DEVICES`

True clears the application device registry during partial restart; False keeps it. Clearing the registry is not equivalent to deleting BlueZ bonds.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.CONNECTION.RECONNECT.PARTIAL_RESTART_CLEAR_DEVICES` (CLI `--bluetooth-connection-reconnect-partial-restart-clear-devices`, ENV `ASHA_BLUETOOTH_CONNECTION_RECONNECT_PARTIAL_RESTART_CLEAR_DEVICES`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--reconn-partial-restart-clear-devices`
- **Environment:** `ASHA_RECONN_PARTIAL_RESTART_CLEAR_DEVICES`

### `RECONN.PARTIAL_RESTART_CLEAR_PROCESSED`

True clears scanner processed-address bookkeeping during partial restart so discovery can reconsider entries; False retains it.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.CONNECTION.RECONNECT.PARTIAL_RESTART_CLEAR_PROCESSED` (CLI `--bluetooth-connection-reconnect-partial-restart-clear-processed`, ENV `ASHA_BLUETOOTH_CONNECTION_RECONNECT_PARTIAL_RESTART_CLEAR_PROCESSED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--reconn-partial-restart-clear-processed`
- **Environment:** `ASHA_RECONN_PARTIAL_RESTART_CLEAR_PROCESSED`

### `RECONN.TOTAL_TIMEOUT`

Seconds budget for the secondary CLI reconnect operation; async path shares it across retries. Native D-Bus Connect uses its own budget.

**Default:**

```json
30.0
```

**Values / validation:** number > 0 up to threading.TIMEOUT_MAX; this + RECONN.ASYNC_TIMEOUT_BUFFER must also stay within threading.TIMEOUT_MAX.

- **Canonical name:** `BLUETOOTH.CONNECTION.RECONNECT.TOTAL_TIMEOUT` (CLI `--bluetooth-connection-reconnect-total-timeout`, ENV `ASHA_BLUETOOTH_CONNECTION_RECONNECT_TOTAL_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--reconn-total-timeout`
- **Environment:** `ASHA_RECONN_TOTAL_TIMEOUT`

### `RECONN.ASYNC_TIMEOUT_BUFFER`

Extra seconds on the caller's future-result wait for asynchronous secondary reconnection; not permission for another wire attempt.

**Default:**

```json
5.0
```

**Values / validation:** number 0..threading.TIMEOUT_MAX; RECONN.TOTAL_TIMEOUT + this buffer must also stay within threading.TIMEOUT_MAX.

- **Canonical name:** `BLUETOOTH.CONNECTION.RECONNECT.ASYNC_TIMEOUT_BUFFER` (CLI `--bluetooth-connection-reconnect-async-timeout-buffer`, ENV `ASHA_BLUETOOTH_CONNECTION_RECONNECT_ASYNC_TIMEOUT_BUFFER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--reconn-async-timeout-buffer`
- **Environment:** `ASHA_RECONN_ASYNC_TIMEOUT_BUFFER`

### `RECONN.PRIMARY_ENABLED`

Explicit opt-in for primary-device reconnect policy; off keeps primary reconnect disabled.

**Default:**

```json
false
```

**Values / validation:** True / False. Session restart required.

- **Canonical name:** `BLUETOOTH.CONNECTION.RECONNECT.PRIMARY_ENABLED` (CLI `--bluetooth-connection-reconnect-primary_enabled`, ENV `ASHA_BLUETOOTH_CONNECTION_RECONNECT_PRIMARY_ENABLED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--reconn-primary-enabled`
- **Environment:** `ASHA_RECONN_PRIMARY_ENABLED`

### `RECONN.PERSISTENT_RECOVERY`

Keep reconnect recovery state persistent across the worker lifecycle.

**Default:**

```json
true
```

**Values / validation:** True / False. Session restart required.

- **Canonical name:** `BLUETOOTH.CONNECTION.RECONNECT.PERSISTENT_RECOVERY` (CLI `--bluetooth-connection-reconnect-persistent_recovery`, ENV `ASHA_BLUETOOTH_CONNECTION_RECONNECT_PERSISTENT_RECOVERY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--reconn-persistent-recovery`
- **Environment:** `ASHA_RECONN_PERSISTENT_RECOVERY`

### `RECONN.PRESENCE_POKE_MIN_INTERVAL`

Minimum seconds between per-MAC presence pokes from reconnect.

**Default:**

```json
3.0
```

**Values / validation:** number; minimum 0; maximum 9223372036.0. Session restart required.

- **Canonical name:** `BLUETOOTH.CONNECTION.RECONNECT.PRESENCE_POKE_MIN_INTERVAL` (CLI `--bluetooth-connection-reconnect-presence_poke_min_interval`, ENV `ASHA_BLUETOOTH_CONNECTION_RECONNECT_PRESENCE_POKE_MIN_INTERVAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--reconn-presence-poke-min-interval`
- **Environment:** `ASHA_RECONN_PRESENCE_POKE_MIN_INTERVAL`

### `RECONN.MGMT_OBSERVER`

Enable the mgmt-socket observer used for adapter/power observations behind reconnect.

**Default:**

```json
true
```

**Values / validation:** True / False. Session restart required.

- **Canonical name:** `BLUETOOTH.CONNECTION.RECONNECT.MGMT_OBSERVER` (CLI `--bluetooth-connection-reconnect-mgmt_observer`, ENV `ASHA_BLUETOOTH_CONNECTION_RECONNECT_MGMT_OBSERVER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--reconn-mgmt-observer`
- **Environment:** `ASHA_RECONN_MGMT_OBSERVER`

### `RECONN.BOND_RECOVERY_ENABLED`

Enable the controlled bond-recovery path in reconnect: on confirmed missing-key evidence (fail-closed, cross-checked against the mgmt observer/current generation) remove the stale bond through Adapter1.RemoveDevice and re-pair once. Other authentication failures, timeouts and unknown failures keep the bond. Disabled pins bonds; the log then explains the likely lost-bond cause and remedy on classified authentication failures.

**Default:**

```json
true
```

**Values / validation:** True / False. Session restart required.

- **Canonical name:** `BLUETOOTH.CONNECTION.RECONNECT.BOND_RECOVERY_ENABLED` (CLI `--bluetooth-connection-reconnect-bond_recovery_enabled`, ENV `ASHA_BLUETOOTH_CONNECTION_RECONNECT_BOND_RECOVERY_ENABLED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--reconn-bond-recovery-enabled`
- **Environment:** `ASHA_RECONN_BOND_RECOVERY_ENABLED`

### `RECONN.ADAPTER_OFF_BUDGET_S`

Reconnect worker's free adapter-off wait budget in seconds; 0 is unbounded.

**Default:**

```json
600.0
```

**Values / validation:** number; minimum 0.0. Session restart required.

- **Canonical name:** `BLUETOOTH.CONNECTION.RECONNECT.ADAPTER_OFF_BUDGET_S` (CLI `--bluetooth-connection-reconnect-adapter-off-budget-s`, ENV `ASHA_BLUETOOTH_CONNECTION_RECONNECT_ADAPTER_OFF_BUDGET_S`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--reconn-adapter-off-budget-s`
- **Environment:** `ASHA_RECONN_ADAPTER_OFF_BUDGET_S`

### `RECONN.IN_PROGRESS_FREE_RETRIES`

Reconnect worker's free in-flight retries; 0 is unbounded.

**Default:**

```json
3
```

**Values / validation:** integer; minimum 0. Session restart required.

- **Canonical name:** `BLUETOOTH.CONNECTION.RECONNECT.IN_PROGRESS_FREE_RETRIES` (CLI `--bluetooth-connection-reconnect-in-progress-free-retries`, ENV `ASHA_BLUETOOTH_CONNECTION_RECONNECT_IN_PROGRESS_FREE_RETRIES`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--reconn-in-progress-free-retries`
- **Environment:** `ASHA_RECONN_IN_PROGRESS_FREE_RETRIES`

### `RECONN.WAIT_SAFETY_SLICE_S`

Missed-signal safety slice in seconds for adapter waits in the reconnect worker; 0 is pure event-driven without slices.

**Default:**

```json
30.0
```

**Values / validation:** number; minimum 0.0. Session restart required.

- **Canonical name:** `BLUETOOTH.CONNECTION.RECONNECT.WAIT_SAFETY_SLICE_S` (CLI `--bluetooth-connection-reconnect-wait-safety-slice-s`, ENV `ASHA_BLUETOOTH_CONNECTION_RECONNECT_WAIT_SAFETY_SLICE_S`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--reconn-wait-safety-slice-s`
- **Environment:** `ASHA_RECONN_WAIT_SAFETY_SLICE_S`

### `RECONN.IMMEDIATE_FIRST`

The reconnect worker first attempt runs immediately when the disconnect event lands; later attempts keep the normal backoff.

**Default:**

```json
true
```

**Values / validation:** True / False. Session restart required.

- **Canonical name:** `RECONNECT.WORKER.IMMEDIATE.FIRST` (CLI `--reconnect-worker-immediate-first`, ENV `ASHA_RECONNECT_WORKER_IMMEDIATE_FIRST`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--reconn-immediate-first`
- **Environment:** `ASHA_RECONN_IMMEDIATE_FIRST`


[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---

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


