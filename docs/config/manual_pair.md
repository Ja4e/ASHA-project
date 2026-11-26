# MANUAL_PAIR Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**2 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

One Pair request; no retries, bond removal or agent takeover.

### `MANUAL_PAIR.INITIAL_DELAY`

Seconds before the manual Pair operation with --manual-pairing, default 3.54; replaces APP.PRE_CONNECT_DELAY in the connector's interruptible settle wait. 0 removes this delay. One Pair request only: no automatic retries, device removal or default-agent takeover.

**Default:**

```json
3.54
```

**Values / validation:** number 0.0..threading.TIMEOUT_MAX; session restart required.

- **Canonical name:** `BLUETOOTH.PAIRING.MANUAL.INITIAL_DELAY` (CLI `--bluetooth-pairing-manual-initial-delay`, ENV `ASHA_BLUETOOTH_PAIRING_MANUAL_INITIAL_DELAY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--manual-pair-initial-delay`
- **Environment:** `ASHA_MANUAL_PAIR_INITIAL_DELAY`

### `MANUAL_PAIR.LOCK_POLL_INTERVAL`

Seconds per interruptible wait while acquiring the manual-pair request lock; cancellation is checked between waits. Not a Pair retry interval.

**Default:**

```json
0.1
```

**Values / validation:** number 0.001..threading.TIMEOUT_MAX; session restart required.

- **Canonical name:** `BLUETOOTH.PAIRING.MANUAL.LOCK_POLL_INTERVAL` (CLI `--bluetooth-pairing-manual-lock-poll-interval`, ENV `ASHA_BLUETOOTH_PAIRING_MANUAL_LOCK_POLL_INTERVAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--manual-pair-lock-poll-interval`
- **Environment:** `ASHA_MANUAL_PAIR_LOCK_POLL_INTERVAL`

[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---

