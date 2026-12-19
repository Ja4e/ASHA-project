# MONITOR Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**6 registered settings.** Frozen `ConnectionMonitorSettings`; session reconstruction
required. These settings govern registered-device health, not discovery. See workspace
`CONFIGURATION.md` for precise confirmation semantics and remaining concurrency limits.
Status non-confirmation is not proof of remote disconnection. Timing values must be
finite and <= `threading.TIMEOUT_MAX`; active/idle sleeps must be positive, TTL/join
may be zero. Confirmation count must be an exact positive platform-sized integer.

### `MONITOR.LOSS_CONFIRMATION_CHECKS`

Consecutive non-confirming read-only status checks required within one pass before local device removal/publication. A connected result stops confirmation. Backend False may mean unknown, not proven disconnection. No delay between checks; does not retry Pair, Connect or writes. Default preserves 2.

**Default:** `2`

**Values / validation:** positive platform-sized integer; session reconstruction required.

- **Canonical name:** `BLUETOOTH.CONNECTION.MONITOR.LOSS_CONFIRMATION_CHECKS` (CLI `--bluetooth-connection-monitor-loss-confirmation-checks`, ENV `ASHA_BLUETOOTH_CONNECTION_MONITOR_LOSS_CONFIRMATION_CHECKS`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `ConnectionMonitorSettings.loss_confirmation_checks`
- **CLI:** `--monitor-loss-confirmation-checks`
- **Environment:** `ASHA_MONITOR_LOSS_CONFIRMATION_CHECKS` (default namespace)
- **Refresh:** session reconstruction, no live refresh

### `MONITOR.ACTIVE_SLEEP`

Seconds between connection-monitor passes while any primary/secondary remains registered; backend reads are additionally gated by CHECK_TTL.

**Default:** `10.0`

**Values / validation:** number > 0 up to threading.TIMEOUT_MAX.

- **Canonical name:** `BLUETOOTH.CONNECTION.MONITOR.ACTIVE_SLEEP` (CLI `--bluetooth-connection-monitor-active-sleep`, ENV `ASHA_BLUETOOTH_CONNECTION_MONITOR_ACTIVE_SLEEP`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `ConnectionMonitorSettings.active_sleep`
- **CLI:** `--monitor-active-sleep`
- **Environment:** `ASHA_MONITOR_ACTIVE_SLEEP` (default namespace)
- **Refresh:** session reconstruction, no live refresh

### `MONITOR.IDLE_SLEEP`

Seconds between connection-monitor passes when no devices are registered; does not start discovery itself.

**Default:** `1.0`

**Values / validation:** number > 0 up to threading.TIMEOUT_MAX.

- **Canonical name:** `BLUETOOTH.CONNECTION.MONITOR.IDLE_SLEEP` (CLI `--bluetooth-connection-monitor-idle-sleep`, ENV `ASHA_BLUETOOTH_CONNECTION_MONITOR_IDLE_SLEEP`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `ConnectionMonitorSettings.idle_sleep`
- **CLI:** `--monitor-idle-sleep`
- **Environment:** `ASHA_MONITOR_IDLE_SLEEP` (default namespace)
- **Refresh:** session reconstruction, no live refresh

### `MONITOR.CHECK_TTL`

Seconds before rechecking a recently verified-connected address; 0 removes this per-device reuse interval. A reported disconnect is rechecked before removal.

**Default:** `5.0`

**Values / validation:** number 0..threading.TIMEOUT_MAX.

- **Canonical name:** `BLUETOOTH.CONNECTION.MONITOR.CHECK_TTL` (CLI `--bluetooth-connection-monitor-check-ttl`, ENV `ASHA_BLUETOOTH_CONNECTION_MONITOR_CHECK_TTL`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `ConnectionMonitorSettings.check_ttl`
- **CLI:** `--monitor-check-ttl`
- **Environment:** `ASHA_MONITOR_CHECK_TTL` (default namespace)
- **Refresh:** session reconstruction, no live refresh

### `MONITOR.JOIN_TIMEOUT`

Seconds allowed for the connection-monitor thread join during stop; independent from audio/reader joins.

**Default:** `5.0`

**Values / validation:** number 0..threading.TIMEOUT_MAX.

- **Canonical name:** `BLUETOOTH.CONNECTION.MONITOR.JOIN_TIMEOUT` (CLI `--bluetooth-connection-monitor-join-timeout`, ENV `ASHA_BLUETOOTH_CONNECTION_MONITOR_JOIN_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **Cached field:** `ConnectionMonitorSettings.join_timeout`
- **CLI:** `--monitor-join-timeout`
- **Environment:** `ASHA_MONITOR_JOIN_TIMEOUT` (default namespace)
- **Refresh:** session reconstruction, no live refresh

TTL only reuses a prior confirmed timestamp; unverified addresses are checked immediately. Cancellation observed before/after status reads abandons the decision; it cannot interrupt an already-blocking call. Local tracker removal publishes the existing recovery event and does not directly unpair a device.

### `MONITOR.ENABLED`

Master switch for the connection-health monitor.

**Default:**

```json
false
```

**Values / validation:** True / False. Session restart required.

- **Canonical name:** `BLUETOOTH.CONNECTION.MONITOR.ENABLED` (CLI `--bluetooth-connection-monitor-enabled`, ENV `ASHA_BLUETOOTH_CONNECTION_MONITOR_ENABLED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--monitor-enabled`
- **Environment:** `ASHA_MONITOR_ENABLED`

## Connection-monitor producer ownership

ConnectionMonitor now serializes worker registration with a lifecycle lock. `start()`
refuses a duplicate or still-retiring live worker without clearing its cancellation
event. Accepted startup creates a fresh event and passes it explicitly to that worker.
A retiring loop cannot switch to a replacement session's event.

`stop()` signals cancellation, captures the worker and joins outside the lock with
cached `MONITOR.JOIN_TIMEOUT`. A timed-out worker remains owned and is warned about;
new startup is refused while it lives. Self-stop requests cancellation without trying
to join itself. A stopped registration is cleared by identity, so completion of an
older stop cannot erase a newer worker. Multiple finished stops are harmless. Thread
construction failure preserves existing state; start failure cancels and retains any
worker that became alive before the error. Join errors propagate with ownership kept.

`start()` returns whether startup was accepted; `stop()` reports whether its captured
worker finished, not global quiescence. A replacement can start after the old worker
has actually exited while an older join is completing. The old stop result must not
be interpreted as saying that replacement is also stopped.

Existing five MONITOR defaults, confirmation counts, TTL reuse/reconciliation, active/
idle spacing, removal/event behavior and daemon choice remain unchanged. Blocking
backend calls are not interrupted. The final status-check/removal gap is not made
atomic against reconnection; device-generation protection remains pending. This is
local worker ownership, not implementation of APP.USE_DAEMON_THREADS or a global
shutdown deadline. No inactive setting was assigned a speculative consumer.


