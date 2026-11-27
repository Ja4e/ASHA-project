# RETRY Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**15 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

Independent retry policies for the three GATT write operations that support one: the automatic volume trigger poke (RETRY.VOLUME_*), the ASHA Start command (RETRY.START_*) and the ASHA Stop command (RETRY.STOP_*). Each policy is independent from configuration through runtime: changing one never changes the other two.

Outstanding reattempts (additional attempts already scheduled by an in-flight retry loop) are invalidated when a new ASHA device connection arrives: each affected loop ends as 'cancelled' with no further write, because its later attempts were decided for the previous connection set. This holds in every policy configuration, including UNLIMITED and delay-based loops (the stream-control engine also ends a loop parked in its inter-attempt wait immediately). First attempts are not reattempts: a write already in flight is never recalled, and commands dispatched after the new connection run their full policy. A pending deferred Stop (STOP_MIN_PAUSE_SECONDS window) and the stop-flag lifecycle are not part of this invalidation; on the poke path the same boundary stops the remaining repetitions of a running one-shot sequence.

### `RETRY.VOLUME_ENABLED`

True retries a failed automatic volume-trigger poke per RETRY.VOLUME_MAX_RETRIES/UNLIMITED. False (the default) preserves the established behaviour exactly: a poke that did not complete ends that device's sequence and nothing is retried. Session restart.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.GATT.RETRY.VOLUME_ENABLED` (CLI `--bluetooth-gatt-retry-volume-enabled`, ENV `ASHA_BLUETOOTH_GATT_RETRY_VOLUME_ENABLED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--retry-volume-enabled`
- **Environment:** `ASHA_RETRY_VOLUME_ENABLED`

### `RETRY.VOLUME_MAX_RETRIES`

Additional attempts allowed after the initial volume poke when RETRY.VOLUME_ENABLED is true and VOLUME_UNLIMITED is false; 0 means the initial poke only. A failed poke writes the same configured volume value again (a level, not a step). Session restart.

**Default:**

```json
0
```

**Values / validation:** integer 0..100000.

- **Canonical name:** `BLUETOOTH.GATT.RETRY.VOLUME_MAX_RETRIES` (CLI `--bluetooth-gatt-retry-volume-max-retries`, ENV `ASHA_BLUETOOTH_GATT_RETRY_VOLUME_MAX_RETRIES`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--retry-volume-max-retries`
- **Environment:** `ASHA_RETRY_VOLUME_MAX_RETRIES`

### `RETRY.VOLUME_UNLIMITED`

True removes the VOLUME_MAX_RETRIES cap while the trigger stays valid and the operation is not cancelled. Explicitly distinct from VOLUME_MAX_RETRIES = 0 (initial attempt only) and from VOLUME_ENABLED = false (no retry at all). Session restart.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `BLUETOOTH.GATT.RETRY.VOLUME_UNLIMITED` (CLI `--bluetooth-gatt-retry-volume-unlimited`, ENV `ASHA_BLUETOOTH_GATT_RETRY_VOLUME_UNLIMITED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--retry-volume-unlimited`
- **Environment:** `ASHA_RETRY_VOLUME_UNLIMITED`

### `RETRY.VOLUME_DELAY_S`

Seconds waited before each additional volume poke; 0 retries immediately. Never a busy loop. Session restart.

**Default:**

```json
0.5
```

**Values / validation:** number 0..60.0.

- **Canonical name:** `BLUETOOTH.GATT.RETRY.VOLUME_DELAY_S` (CLI `--bluetooth-gatt-retry-volume-delay-s`, ENV `ASHA_BLUETOOTH_GATT_RETRY_VOLUME_DELAY_S`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--retry-volume-delay-s`
- **Environment:** `ASHA_RETRY_VOLUME_DELAY_S`

### `RETRY.VOLUME_ON_UNCERTAIN`

What a poke with an uncertain remote outcome may do: 'never' stops the sequence (the volume value may already have been applied remotely; a blind repeat is not authorized by default), 'retry' explicitly authorizes repeating the same level write after the normal delay. Session restart.

**Default:**

```json
"never"
```

**Values / validation:** 'never', 'retry'.

- **Canonical name:** `BLUETOOTH.GATT.RETRY.VOLUME_ON_UNCERTAIN` (CLI `--bluetooth-gatt-retry-volume-on-uncertain`, ENV `ASHA_BLUETOOTH_GATT_RETRY_VOLUME_ON_UNCERTAIN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--retry-volume-on-uncertain`
- **Environment:** `ASHA_RETRY_VOLUME_ON_UNCERTAIN`

### `RETRY.START_ENABLED`

True retries a failed ASHA Start write per RETRY.START_MAX_RETRIES/UNLIMITED. False attempts Start once per transition. Independent from RETRY.VOLUME_* and RETRY.STOP_*. Session restart.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `ASHA.STREAM.RECOVERY.START_ENABLED` (CLI `--asha-stream-recovery-start-enabled`, ENV `ASHA_ASHA_STREAM_RECOVERY_START_ENABLED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--retry-start-enabled`
- **Environment:** `ASHA_RETRY_START_ENABLED`

### `RETRY.START_MAX_RETRIES`

Additional attempts allowed after the initial Start write when RETRY.START_ENABLED is true and START_UNLIMITED is false; 0 means the initial write only. Session restart.

**Default:**

```json
3
```

**Values / validation:** integer 0..100000.

- **Canonical name:** `ASHA.STREAM.RECOVERY.START_MAX_RETRIES` (CLI `--asha-stream-recovery-start-max-retries`, ENV `ASHA_ASHA_STREAM_RECOVERY_START_MAX_RETRIES`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--retry-start-max-retries`
- **Environment:** `ASHA_RETRY_START_MAX_RETRIES`

### `RETRY.START_UNLIMITED`

True removes the START_MAX_RETRIES cap while the Start operation stays valid (desired state unchanged, device connected, not shutting down) and the attempt sequence is not cancelled. Explicitly distinct from START_MAX_RETRIES = 0 and from START_ENABLED = false. Still obeys every safety rule: cancellation, shutdown, device removal, obsolete desired state, and the configured delay. Session restart.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `ASHA.STREAM.RECOVERY.START_UNLIMITED` (CLI `--asha-stream-recovery-start-unlimited`, ENV `ASHA_ASHA_STREAM_RECOVERY_START_UNLIMITED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--retry-start-unlimited`
- **Environment:** `ASHA_RETRY_START_UNLIMITED`

### `RETRY.START_DELAY_S`

Seconds waited before each additional Start attempt; 0 retries immediately. Never a busy loop. Session restart.

**Default:**

```json
0.5
```

**Values / validation:** number 0..60.0.

- **Canonical name:** `ASHA.STREAM.RECOVERY.START_DELAY_S` (CLI `--asha-stream-recovery-start-delay-s`, ENV `ASHA_ASHA_STREAM_RECOVERY_START_DELAY_S`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--retry-start-delay-s`
- **Environment:** `ASHA_RETRY_START_DELAY_S`

### `RETRY.START_ON_UNCERTAIN`

What a Start write with an uncertain remote outcome may do: 'never' leaves the attempt unconfirmed (repeating Start is protocol-safe, but the default does not assume that), 'retry' explicitly authorizes repeating the same Start command after the normal delay. Session restart.

**Default:**

```json
"never"
```

**Values / validation:** 'never', 'retry'.

- **Canonical name:** `ASHA.STREAM.RECOVERY.START_ON_UNCERTAIN` (CLI `--asha-stream-recovery-start-on-uncertain`, ENV `ASHA_ASHA_STREAM_RECOVERY_START_ON_UNCERTAIN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--retry-start-on-uncertain`
- **Environment:** `ASHA_RETRY_START_ON_UNCERTAIN`

### `RETRY.STOP_ENABLED`

True retries a failed ASHA Stop write per RETRY.STOP_MAX_RETRIES/UNLIMITED. False attempts Stop once per transition. Independent from RETRY.VOLUME_* and RETRY.START_*. Session restart.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `ASHA.STREAM.RECOVERY.STOP_ENABLED` (CLI `--asha-stream-recovery-stop-enabled`, ENV `ASHA_ASHA_STREAM_RECOVERY_STOP_ENABLED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--retry-stop-enabled`
- **Environment:** `ASHA_RETRY_STOP_ENABLED`

### `RETRY.STOP_MAX_RETRIES`

Additional attempts allowed after the initial Stop write when RETRY.STOP_ENABLED is true and STOP_UNLIMITED is false; 0 means the initial write only. Session restart.

**Default:**

```json
3
```

**Values / validation:** integer 0..100000.

- **Canonical name:** `ASHA.STREAM.RECOVERY.STOP_MAX_RETRIES` (CLI `--asha-stream-recovery-stop-max-retries`, ENV `ASHA_ASHA_STREAM_RECOVERY_STOP_MAX_RETRIES`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--retry-stop-max-retries`
- **Environment:** `ASHA_RETRY_STOP_MAX_RETRIES`

### `RETRY.STOP_UNLIMITED`

True removes the STOP_MAX_RETRIES cap while the Stop operation stays valid (desired state unchanged, device connected, not shutting down) and the attempt sequence is not cancelled. Explicitly distinct from STOP_MAX_RETRIES = 0 and from STOP_ENABLED = false. Still obeys every safety rule: cancellation, shutdown, device removal, obsolete desired state, and the configured delay. Session restart.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `ASHA.STREAM.RECOVERY.STOP_UNLIMITED` (CLI `--asha-stream-recovery-stop-unlimited`, ENV `ASHA_ASHA_STREAM_RECOVERY_STOP_UNLIMITED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--retry-stop-unlimited`
- **Environment:** `ASHA_RETRY_STOP_UNLIMITED`

### `RETRY.STOP_DELAY_S`

Seconds waited before each additional Stop attempt; 0 retries immediately. Never a busy loop. Session restart.

**Default:**

```json
0.5
```

**Values / validation:** number 0..60.0.

- **Canonical name:** `ASHA.STREAM.RECOVERY.STOP_DELAY_S` (CLI `--asha-stream-recovery-stop-delay-s`, ENV `ASHA_ASHA_STREAM_RECOVERY_STOP_DELAY_S`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--retry-stop-delay-s`
- **Environment:** `ASHA_RETRY_STOP_DELAY_S`

### `RETRY.STOP_ON_UNCERTAIN`

What a Stop write with an uncertain remote outcome may do: 'never' leaves the attempt unconfirmed, 'retry' explicitly authorizes repeating the same Stop command after the normal delay. Session restart.

**Default:**

```json
"never"
```

**Values / validation:** 'never', 'retry'.

- **Canonical name:** `ASHA.STREAM.RECOVERY.STOP_ON_UNCERTAIN` (CLI `--asha-stream-recovery-stop-on-uncertain`, ENV `ASHA_ASHA_STREAM_RECOVERY_STOP_ON_UNCERTAIN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--retry-stop-on-uncertain`
- **Environment:** `ASHA_RETRY_STOP_ON_UNCERTAIN`

[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---

