# FORWARDING_HOLD Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**15 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

Coordination between the ASHA stream-control engine and the `asha_pipewire_sink` forwarding gate. The sink exposes ONE local control socket (its `control_socket` startup option) whose HOLD/RELEASE commands stop or resume audio delivery to the hearing aids while the virtual PipeWire sink stays active and the media player keeps playing. When this group is enabled, the engine holds forwarding before an ASHA Stop command, keeps the gate held while the stream is stopped or recovering, and releases it only after an ASHA Start dispatch was acknowledged by every targeted device — replacing the manual pause/resume round trip for stream recovery. The strongest readiness signal this application has is the Start write completing with response (no ASHA AudioStatus subscription exists): an acknowledged release means the commands were accepted, not that a hearing aid confirmed its own stream state.

### `FORWARDING_HOLD.ENABLED`

Master switch.  False (the default) preserves the historical behaviour exactly: the engine never contacts the sink's control socket and every other key of this group is inert.  True enables the hold-before-stop coordination described above, including the explicit stream-recovery request path (a Start dispatch issued without waiting for a PipeWire playback-state transition).  Requires ASHA_CONTROL.ENABLED for the coordinated operations to exist; the coordinator itself still starts so the recovery request can report why it cannot run.  Session restart.

Off by default. With it off nothing contacts a control socket and every other `FORWARDING_HOLD` key is inert. The design, the sink support matrix and the recovery sequence are in docs/forwarding_hold.md.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `ASHA.FORWARDING.HOLD.ENABLED` (CLI `--asha-forwarding-hold-enabled`, ENV `ASHA_ASHA_FORWARDING_HOLD_ENABLED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--forwarding-hold-enabled`
- **Environment:** `ASHA_FORWARDING_HOLD_ENABLED`

### `FORWARDING_HOLD.SOCKET_PATH`

Path of the sink's control socket.  Empty (the default) resolves to the sink's default location, $XDG_RUNTIME_DIR/asha_pipewire_sink/control.sock.  Use the same value the sink was started with (its control_socket startup option) when it was overridden there; "none" on the sink side disables its control interface, and with no socket this feature reports every request as unavailable under the configured failure policy.  Session restart.

Must match the `--control_socket` the sink was started with; empty uses the sink's own default path. The manager never creates a control socket.

**Default:**

```json
""
```

**Values / validation:** filesystem path (empty = the sink's default location).

- **Canonical name:** `ASHA.FORWARDING.HOLD.SOCKET_PATH` (CLI `--asha-forwarding-hold-socket-path`, ENV `ASHA_ASHA_FORWARDING_HOLD_SOCKET_PATH`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--forwarding-hold-socket-path`
- **Environment:** `ASHA_FORWARDING_HOLD_SOCKET_PATH`

### `FORWARDING_HOLD.REQUEST_TIMEOUT`

Per-request bound (seconds) for one HOLD/RELEASE/STATE exchange with the control socket, including the connect attempt.  A request that exceeds the bound is reported as not acknowledged (the sink side may still have executed it; the local gate knowledge is reset to unknown and the connection dropped, so the next request starts clean).  Session restart.

Bounds every acknowledged request (HOLD, RELEASE, STATE, STREAM, RESTART). No request ever blocks a caller longer than this.

**Default:**

```json
5.0
```

**Values / validation:** 0.1 .. 60.0 seconds.

- **Canonical name:** `ASHA.FORWARDING.HOLD.REQUEST_TIMEOUT` (CLI `--asha-forwarding-hold-request-timeout`, ENV `ASHA_ASHA_FORWARDING_HOLD_REQUEST_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--forwarding-hold-request-timeout`
- **Environment:** `ASHA_FORWARDING_HOLD_REQUEST_TIMEOUT`

### `FORWARDING_HOLD.ON_HOLD_FAILURE`

Deliberate failure policy for a hold that the sink did not acknowledge before a Stop dispatch: 'abort' (the default) skips that stop dispatch and reports it failed -- audio keeps flowing to the aids instead of running into a stream that is being closed, and no silent assumption of "forwarding held" ever occurs.  'proceed' writes the Stop command anyway after logging the failed hold (deliberate opt-in for setups where stopping the ASHA stream matters more than the forwarding guarantee).  Either way the request failure itself is always logged with its cause.  Session restart.

`abort` is the safe default: a stop is never written without an acknowledged hold. `proceed` is a deliberate opt-in and never opens or closes the gate afterwards.

**Default:**

```json
"abort"
```

**Values / validation:** abort / proceed.

- **Canonical name:** `ASHA.FORWARDING.HOLD.ON_HOLD_FAILURE` (CLI `--asha-forwarding-hold-on-hold-failure`, ENV `ASHA_ASHA_FORWARDING_HOLD_ON_HOLD_FAILURE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--forwarding-hold-on-hold-failure`
- **Environment:** `ASHA_FORWARDING_HOLD_ON_HOLD_FAILURE`

### `FORWARDING_HOLD.ENGAGE`

Which stop dispatches arm the hold: 'recovery' (the default) holds only around the explicit stream-recovery operation (request_stream_recovery), leaving the ordinary pause-driven stop/start cycle exactly as it was; 'all-stops' additionally arms the hold before EVERY stop dispatch (including the pause-driven one), releasing after each acknowledged Start.  'all-stops' requires ASHA_CONTROL.ENABLED and ASHA_CONTROL.START_DISPATCH_ENABLED (validated at startup): with no Start dispatch the gate would stay held after every resume.  Session restart.

`recovery` holds only around the explicit/automatic recovery; `all-stops` also holds around every observed pause-driven stop and restarts on the next observed resume. `all-stops` needs the ASHA_CONTROL start and stop dispatch.

**Default:**

```json
"recovery"
```

**Values / validation:** recovery / all-stops.

- **Canonical name:** `ASHA.FORWARDING.HOLD.ENGAGE` (CLI `--asha-forwarding-hold-engage`, ENV `ASHA_ASHA_FORWARDING_HOLD_ENGAGE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--forwarding-hold-engage`
- **Environment:** `ASHA_FORWARDING_HOLD_ENGAGE`

### `FORWARDING_HOLD.RELEASE_ON_SHUTDOWN`

True (the default) performs one best-effort release at shutdown when the last sink-acknowledged state is held-by-us AND the sink reports the ASHA stream ready (STREAMING): the manager is leaving, and a gate left held would keep a healthy sink muted with nobody left to release it.  A stream that is not confirmed ready is never opened at shutdown (a failed or unfinished recovery keeps the gate held, as everywhere else).  False keeps the gate exactly as it is (deliberate choice for setups where an external controller owns the gate between manager runs).  A release that the sink does not acknowledge is logged and never retried.  Session restart.

The shutdown release only happens when the sink reports the stream ready; a stream not confirmed ready is left held.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `ASHA.FORWARDING.HOLD.RELEASE_ON_SHUTDOWN` (CLI `--asha-forwarding-hold-release-on-shutdown`, ENV `ASHA_ASHA_FORWARDING_HOLD_RELEASE_ON_SHUTDOWN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--forwarding-hold-release-on-shutdown`
- **Environment:** `ASHA_FORWARDING_HOLD_RELEASE_ON_SHUTDOWN`

### `FORWARDING_HOLD.RECONNECT_COOLDOWN`

Minimum interval (seconds) between real connect attempts to the control socket after a failure.  Connections are established lazily per operation (there is no background polling), so the cooldown only paces repeated operations against a dead or missing socket instead of allowing a tight connect loop.  0 disables the pacing entirely.  Session restart.

Operations are request-driven, so there is no background reconnect loop to pace; this only spaces attempts after a failure.

**Default:**

```json
2.0
```

**Values / validation:** 0.0 .. 3600.0 seconds.

- **Canonical name:** `ASHA.FORWARDING.HOLD.RECONNECT_COOLDOWN` (CLI `--asha-forwarding-hold-reconnect-cooldown`, ENV `ASHA_ASHA_FORWARDING_HOLD_RECONNECT_COOLDOWN`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--forwarding-hold-reconnect-cooldown`
- **Environment:** `ASHA_FORWARDING_HOLD_RECONNECT_COOLDOWN`

### `FORWARDING_HOLD.WORKER_JOIN_TIMEOUT`

Shutdown join bound (seconds) for the coordinator's private request loop, the same lifecycle knob class as every other component join timeout.  The release-before-stop of the loop itself is bounded by REQUEST_TIMEOUT, not by this value.  Session restart.

Bounds the join of the coordinator's private loop thread at shutdown.

**Default:**

```json
3.0
```

**Values / validation:** number 0..60.0; 0 does not wait for the loop.

- **Canonical name:** `ASHA.FORWARDING.HOLD.WORKER_JOIN_TIMEOUT` (CLI `--asha-forwarding-hold-worker-join-timeout`, ENV `ASHA_ASHA_FORWARDING_HOLD_WORKER_JOIN_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--forwarding-hold-worker-join-timeout`
- **Environment:** `ASHA_FORWARDING_HOLD_WORKER_JOIN_TIMEOUT`

### `FORWARDING_HOLD.RESTART_VIA`

How the ASHA stream is restarted and how readiness is confirmed.  'native' asks the sink to restart the stream through its own lifecycle (control command RESTART: ACP Stop on every side, then ACP Start with the AudioStatus acknowledgement awaited, encoder and sequence counter reset) and confirms readiness with STREAM (state STREAMING and a stream generation newer than the one observed at the hold); no Start is written from Python, so there is never a duplicate Start.  'gatt' keeps the Start dispatch of the ASHA_CONTROL engine and treats an acknowledged Start write as readiness (the weaker signal; for sinks that only have the forwarding gate).  'auto' (the default) uses 'native' when the sink answers STREAM and 'gatt' otherwise.  'native' against a sink without stream control fails the hold under ON_HOLD_FAILURE.  Session restart.

`native` runs the restart through the sink's own lifecycle and confirms readiness with the sink's STREAM report; `gatt` keeps the ASHA_CONTROL Start dispatch and can only treat an acknowledged write as readiness. `auto` picks `native` when the sink supports it. See docs/forwarding_hold.md.

**Default:**

```json
"auto"
```

**Values / validation:** auto / native / gatt.

- **Canonical name:** `ASHA.FORWARDING.HOLD.RESTART_VIA` (CLI `--asha-forwarding-hold-restart-via`, ENV `ASHA_ASHA_FORWARDING_HOLD_RESTART_VIA`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--forwarding-hold-restart-via`
- **Environment:** `ASHA_FORWARDING_HOLD_RESTART_VIA`

### `FORWARDING_HOLD.READY_MODE`

How readiness is OBSERVED while the gate is held.  'events' (the default) subscribes to the sink's persistent stream-state event protocol (SUBSCRIBE on a dedicated control-socket connection): the manager waits for the sink's own STREAMING notification with a stream generation newer than the baseline taken at the hold -- no periodic polling, no timed queries.  A sink that cannot answer SUBSCRIBE (an older sink binary) fails the readiness wait explicitly; it never silently falls back to polling.  'poll' is the explicit legacy mode: the manager queries STREAM every READY_POLL_INTERVAL seconds; select it only for sinks without the event protocol (the choice is reported in the log).  Session restart.

**Default:**

```json
"events"
```

**Values / validation:** events / poll.

- **Canonical name:** `ASHA.STREAM.READINESS.READY_MODE` (CLI `--asha-stream-readiness-ready-mode`, ENV `ASHA_ASHA_STREAM_READINESS_READY_MODE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--forwarding-hold-ready-mode`
- **Environment:** `ASHA_FORWARDING_HOLD_READY_MODE`

### `FORWARDING_HOLD.READY_TIMEOUT`

Longest wait (seconds) for the sink to report the restarted stream ready before the recovery attempt is given up. A timeout never releases the gate: forwarding stays held until a later attempt succeeds (AUTO_RECOVER or another explicit request).  Session restart.

A timeout never releases the gate.

**Default:**

```json
20.0
```

**Values / validation:** 0.5 .. 600.0 seconds.

- **Canonical name:** `ASHA.STREAM.READINESS.READY_TIMEOUT` (CLI `--asha-stream-readiness-ready-timeout`, ENV `ASHA_ASHA_STREAM_READINESS_READY_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--forwarding-hold-ready-timeout`
- **Environment:** `ASHA_FORWARDING_HOLD_READY_TIMEOUT`

### `FORWARDING_HOLD.READY_POLL_INTERVAL`

DEPRECATED for readiness: only the explicit legacy READY_MODE='poll' queries STREAM this often (each query is bounded by REQUEST_TIMEOUT); the default event-driven readiness never polls and ignores this value.  Kept for existing configurations and tests.  Session restart.

**Default:**

```json
0.25
```

**Values / validation:** 0.05 .. 10.0 seconds.

- **Canonical name:** `ASHA.STREAM.READINESS.READY_POLL_INTERVAL` (CLI `--asha-stream-readiness-ready-poll-interval`, ENV `ASHA_ASHA_STREAM_READINESS_READY_POLL_INTERVAL`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--forwarding-hold-ready-poll-interval`
- **Environment:** `ASHA_FORWARDING_HOLD_READY_POLL_INTERVAL`

### `FORWARDING_HOLD.AUTO_RECOVER`

True runs the stream recovery automatically when the ASHA stream is left closed while PipeWire is still STREAMING -- the case where no playback-state transition will ever arrive: a Start dispatch of the ASHA_CONTROL engine that ended failed or unconfirmed while the observed state is still STREAMING, or a recovery attempt that did not reach readiness.  Each recovery is scheduled AUTO_RECOVER_DELAY seconds later, only if nothing newer has happened meanwhile, and at most AUTO_RECOVER_MAX_ATTEMPTS times per episode (an episode ends with a confirmed start or the next real playback transition).  False (the default) never recovers on its own; request_stream_recovery remains available.  Needs FORWARDING_HOLD.ENABLED and the ASHA_CONTROL start and stop dispatch.  Session restart.

The automatic trigger for a stream left closed while PipeWire is still STREAMING. Bounded per episode by AUTO_RECOVER_MAX_ATTEMPTS.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `ASHA.FORWARDING.RECOVERY.AUTO_RECOVER` (CLI `--asha-forwarding-recovery-auto-recover`, ENV `ASHA_ASHA_FORWARDING_RECOVERY_AUTO_RECOVER`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--forwarding-hold-auto-recover`
- **Environment:** `ASHA_FORWARDING_HOLD_AUTO_RECOVER`

### `FORWARDING_HOLD.AUTO_RECOVER_DELAY`

Seconds an automatic recovery waits after the triggering event, so a transient failure can settle and a newer playback transition can supersede it.  Session restart.

A newer playback transition supersedes a pending automatic recovery.

**Default:**

```json
3.0
```

**Values / validation:** 0.0 .. 3600.0 seconds.

- **Canonical name:** `ASHA.FORWARDING.RECOVERY.AUTO_RECOVER_DELAY` (CLI `--asha-forwarding-recovery-auto-recover-delay`, ENV `ASHA_ASHA_FORWARDING_RECOVERY_AUTO_RECOVER_DELAY`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--forwarding-hold-auto-recover-delay`
- **Environment:** `ASHA_FORWARDING_HOLD_AUTO_RECOVER_DELAY`

### `FORWARDING_HOLD.AUTO_RECOVER_MAX_ATTEMPTS`

Automatic recovery attempts per episode; after the last one the gate stays held and the failure is logged (nothing retries unboundedly).  Session restart.

**Default:**

```json
3
```

**Values / validation:** integer 1..100.

- **Canonical name:** `ASHA.FORWARDING.RECOVERY.AUTO_RECOVER_MAX_ATTEMPTS` (CLI `--asha-forwarding-recovery-auto-recover-max-attempts`, ENV `ASHA_ASHA_FORWARDING_RECOVERY_AUTO_RECOVER_MAX_ATTEMPTS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--forwarding-hold-auto-recover-max-attempts`
- **Environment:** `ASHA_FORWARDING_HOLD_AUTO_RECOVER_MAX_ATTEMPTS`
