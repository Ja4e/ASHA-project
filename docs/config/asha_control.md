# ASHA_CONTROL Configuration

[Wiki home](../README.md) · [All sections](README.md) · [Read Me](RECOMMENDATIONS.md)

**20 registered settings.** Defaults and behavior below are taken from the annotated source. Read the [shared value formats and precedence rules](README.md) first; ordinary changes require an application restart.

ASHA AudioControlPoint Start/Stop writes, driven by the observed asha_pipewire_sink PipeWire stream state (opcodes 0x01/0x02). The retry behaviour of these writes lives in the RETRY section (RETRY.START_*, RETRY.STOP_*); the volume trigger is a different operation with its own policy (RETRY.VOLUME_*) and is never used here.

### `ASHA_CONTROL.ENABLED`

True lets the observed ASHA sink stream state issue ASHA AudioControlPoint commands: The transition to the sink's STREAMING state writes the protocol Start command, the transition to PAUSED writes Stop, per connected device. False (the default) disables every automatic PipeWire-triggered Start/Stop write; manual GTK GATT volume and the automatic volume trigger are independent of this switch. A write outcome never feeds back into stream detection either way. The sink keeps owning the LE CoC audio transport; a Start written while that transport is closed is reported as a failed write attempt, not hidden. Session restart.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `ASHA.STREAM.CONTROL.ENABLED` (CLI `--asha-stream-control-enabled`, ENV `ASHA_ASHA_STREAM_CONTROL_ENABLED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-control-enabled`
- **Environment:** `ASHA_ASHA_CONTROL_ENABLED`

### `ASHA_CONTROL.START_DISPATCH_ENABLED`

True lets the observed transition to the sink's STREAMING state write the ASHA Start command to each connected device, when ASHA_CONTROL.ENABLED is also True. False suppresses every automatic Start write while leaving the Stop dispatch, the volume trigger and ASHA.RESTART_SINK_ON_STREAMING_TRANSITION fully independent. The sink's FIRST reported STREAMING of a reader session (the startup resume after the initial PAUSED report) never writes Start either way: It is a stream-creation artifact, not a user-facing resume. A write outcome never feeds back into stream detection. Session restart.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `ASHA.STREAM.CONTROL.START_DISPATCH_ENABLED` (CLI `--asha-stream-control-start-dispatch-enabled`, ENV `ASHA_ASHA_STREAM_CONTROL_START_DISPATCH_ENABLED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-control-start-dispatch-enabled`
- **Environment:** `ASHA_ASHA_CONTROL_START_DISPATCH_ENABLED`

### `ASHA_CONTROL.STOP_DISPATCH_ENABLED`

True lets the observed transition to the sink's PAUSED state write the ASHA Stop command to each connected device, when ASHA_CONTROL.ENABLED is also True. False suppresses every automatic Stop write while leaving the Start dispatch, the volume trigger and ASHA.RESTART_SINK_ON_STREAMING_TRANSITION fully independent. A write outcome never feeds back into stream detection. Session restart.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `ASHA.STREAM.CONTROL.STOP_DISPATCH_ENABLED` (CLI `--asha-stream-control-stop-dispatch-enabled`, ENV `ASHA_ASHA_STREAM_CONTROL_STOP_DISPATCH_ENABLED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-control-stop-dispatch-enabled`
- **Environment:** `ASHA_ASHA_CONTROL_STOP_DISPATCH_ENABLED`

### `ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS`

Minimum duration (seconds) the reported PAUSED state must hold before the Stop command is written to the hearing aids. The stop dispatch is deferred for this long; if the stream resumes (PAUSED -> STREAMING) before the deadline elapses, the Stop is discarded and never sent, and the measured PAUSED -> STREAMING duration was shorter than the minimum. A pause that holds dispatches its Stop at the deadline. Repeated PAUSED reports never re-arm the deadline, and the session-baseline rules (the initial PAUSED before any observed STREAMING and the first STREAMING of a reader session) still apply unchanged. Rapid PAUSED/STREAMING flapping therefore no longer churns the aid's AudioControlPoint or lands a stale Stop on a freshly resumed stream (field log 2026-10-15). 0.0 dispatches immediately (the historical behavior).

**Default:**

```json
30.0
```

**Values / validation:** 0.0.. 3600.0 seconds.

- **Canonical name:** `ASHA.STREAM.CONTROL.STOP_MIN_PAUSE_SECONDS` (CLI `--asha-stream-control-stop-min-pause-seconds`, ENV `ASHA_ASHA_STREAM_CONTROL_STOP_MIN_PAUSE_SECONDS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-control-stop-min-pause-seconds`
- **Environment:** `ASHA_ASHA_CONTROL_STOP_MIN_PAUSE_SECONDS`


** coordination (the field-report fix):** the effective window is `max(this setting, ASHA.SILENCE_HOLD_SECONDS)` — the manager's stop may never fire before the sink's own hold decision. An out-of-band stop earlier would kill the hold's stream while the sink's state machine still believes it is Streaming, and the resume would then skip the ACP Start (nothing streams again). When the clamp extends the window the manager logs `[ASHA-CONTROL] deferred-stop window extended …`. Under `ASHA.SILENCE_FOREVER` the pause-driven stop is not dispatched at all (the sink never stops on a pause).
### `ASHA_CONTROL.STOP_FLAG_REARM`

Lifecycle of the ASHA-CONTROL stop flag (the engine's outstanding 'stop' desire plus its deferred STOP_MIN_PAUSE_SECONDS window arm). 'per-pause-episode' (the default) re-arms the flag every time a pause episode enters the minimum-pause window: Every qualifying pause of a connection session is decided on its own merits and may dispatch its own Stop, and the flag is released whenever the observed state moves on without a new command (a short-pause discard or a resume without a Start dispatch). 'once-per-session' arms the flag at most once per connection session (a new sink reader session resets it): After the first window entry -- fired or discarded -- later pauses of the same session no longer re-arm the flag; the legacy pre-release semantics retained as an explicit rollback/field-diagnostic mode. In both modes repeated PAUSED reports of the same pause never re-arm the deadline or the flag, session boundaries and shutdown discard a pending deferral, and 0.0 STOP_MIN_PAUSE_SECONDS bypasses the flag entirely (no window, immediate dispatch). The GATT one-shot volume trigger and ASHA.RESTART_SINK_ON_STREAMING_TRANSITION are independent of this key. Session restart.

**Default:**

```json
"per-pause-episode"
```

**Values / validation:** per-pause-episode / once-per-session.

- **Canonical name:** `ASHA.STREAM.CONTROL.STOP_FLAG_REARM` (CLI `--asha-stream-control-stop-flag-rearm`, ENV `ASHA_ASHA_STREAM_CONTROL_STOP_FLAG_REARM`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-control-stop-flag-rearm`
- **Environment:** `ASHA_ASHA_CONTROL_STOP_FLAG_REARM`

### `ASHA_CONTROL.RESTART_AFTER_STOP`

True runs the coordinated stream recovery (the same operation as FORWARDING_HOLD.AUTO_RECOVER and the explicit request_stream_recovery: Acknowledged forwarding hold when FORWARDING_HOLD.ENABLED, ASHA Stop, ASHA Start, release only after the restart is confirmed) once an ordinary pause-driven ASHA Stop dispatch finished with EVERY targeted device's write acknowledged. A failed, uncertain, cancelled or superseded Stop never restarts, and neither does the recovery's own Stop, so a failing restart cannot loop. One restart per Stop dispatch, however many devices it covered. Needs ASHA_CONTROL.ENABLED and both dispatch switches. Independent of ASHA_CONTROL.RESTART_ON_STREAMING_TO_PAUSED. False (the default) preserves the historical behavior exactly. Session restart.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `ASHA.STREAM.CONTROL.RECOVERY.RESTART_AFTER_STOP` (CLI `--asha-stream-control-recovery-restart-after-stop`, ENV `ASHA_ASHA_STREAM_CONTROL_RECOVERY_RESTART_AFTER_STOP`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-control-restart-after-stop`
- **Environment:** `ASHA_ASHA_CONTROL_RESTART_AFTER_STOP`

### `ASHA_CONTROL.RESTART_ON_STREAMING_TO_PAUSED`

True runs the same coordinated stream recovery as soon as the sink reports PAUSED right after STREAMING, in place of the ordinary pause-driven Stop (the recovery contains its own Stop) and without waiting for ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS. Only a real STREAMING -> PAUSED transition counts: The first PAUSED of a reader session (no STREAMING observed yet), a repeated PAUSED report and every other transition never restart. A new STREAMING -> PAUSED while an earlier recovery is still running supersedes it (the older one stops without releasing the gate). Needs ASHA_CONTROL.ENABLED and both dispatch switches; without them the ordinary pause handling applies. Independent of ASHA_CONTROL.RESTART_AFTER_STOP. False (the default) preserves the historical behavior exactly. Session restart.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `ASHA.STREAM.CONTROL.RECOVERY.RESTART_ON_STREAMING_TO_PAUSED` (CLI `--asha-stream-control-recovery-restart-on-streaming-to-paused`, ENV `ASHA_ASHA_STREAM_CONTROL_RECOVERY_RESTART_ON_STREAMING_TO_PAUSED`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-control-restart-on-streaming-to-paused`
- **Environment:** `ASHA_ASHA_CONTROL_RESTART_ON_STREAMING_TO_PAUSED`

### `ASHA_CONTROL.CONTROL_ID`

ASHA AudioControlPoint characteristic UUID (the official ASHA GATT service assignment; the same value the sink's own documentation prints for the control point). Start and Stop are written here with the ASHA-required Write-with-response semantics the existing backends already use. Values are sent as raw bytes; this is not the volume characteristic and not the GTK manual UUID.

**Default:**

```json
"f0d4de7e-4a88-476c-9d9f-1937b0996cc0"
```

**Values / validation:** 16-bit, 32-bit or canonical 128-bit Bluetooth UUID.

- **Canonical name:** `ASHA.STREAM.CONTROL.CONTROL_ID` (CLI `--asha-stream-control-control-id`, ENV `ASHA_ASHA_STREAM_CONTROL_CONTROL_ID`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-control-control-id`
- **Environment:** `ASHA_ASHA_CONTROL_CONTROL_ID`

### `ASHA_CONTROL.AUDIO_STATUS_ID`

ASHA AudioStatus characteristic UUID, kept for documentation and future status handling. This application does not subscribe to AudioStatus notifications, so a completed Start or Stop write is reported as a written command, never as a confirmed hearing-aid stream state; the distinction is stated in every published outcome. Session restart.

**Default:**

```json
"38663f1a-e711-4cac-b641-326b56404837"
```

**Values / validation:** 16-bit, 32-bit or canonical 128-bit Bluetooth UUID.

- **Canonical name:** `ASHA.STREAM.CONTROL.AUDIO_STATUS_ID` (CLI `--asha-stream-control-audio-status-id`, ENV `ASHA_ASHA_STREAM_CONTROL_AUDIO_STATUS_ID`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-control-audio-status-id`
- **Environment:** `ASHA_ASHA_CONTROL_AUDIO_STATUS_ID`

### `ASHA_CONTROL.OPCODE_START`

Opcode byte of the ASHA AudioControlPoint Start command (the first payload byte the engine writes to CONTROL_ID). The registered default 1 is the official ASHA Start opcode; the value is written verbatim as one byte, so a field firmware that deviates from the specification can be served without a code change. Session restart.

**Default:**

```json
1
```

**Values / validation:** integer 0..255 (booleans rejected).

- **Canonical name:** `ASHA.STREAM.CONTROL.OPCODE_START` (CLI `--asha-stream-control-opcode-start`, ENV `ASHA_ASHA_STREAM_CONTROL_OPCODE_START`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-control-opcode-start`
- **Environment:** `ASHA_ASHA_CONTROL_OPCODE_START`

### `ASHA_CONTROL.OPCODE_STOP`

Opcode byte of the ASHA AudioControlPoint Stop command (the whole single-byte Stop payload the engine writes to CONTROL_ID). The registered default 2 is the official ASHA Stop opcode; the value is written verbatim as one byte. Session restart.

**Default:**

```json
2
```

**Values / validation:** integer 0..255 (booleans rejected).

- **Canonical name:** `ASHA.STREAM.CONTROL.OPCODE_STOP` (CLI `--asha-stream-control-opcode-stop`, ENV `ASHA_ASHA_STREAM_CONTROL_OPCODE_STOP`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-control-opcode-stop`
- **Environment:** `ASHA_ASHA_CONTROL_OPCODE_STOP`

### `ASHA_CONTROL.VOLUME_BASE`

Numeric base used to decode the registered ASHA_CONTROL.VOLUME hex byte string into the Start payload's volume byte. The registered default 16 reproduces the manual-GATT hex grammar exactly (VOLUME "0x00" -> payload byte 0x00); the owner-profile validation rejects any VOLUME/base combination that does not decode (invalid before any resource is created). Session restart.

**Default:**

```json
16
```

**Values / validation:** integer 2..36 (Python int base domain; booleans rejected); must also decode ASHA_CONTROL.VOLUME (the default "0x00" decodes under 16 and 34..36).

- **Canonical name:** `ASHA.VOLUME.START_PAYLOAD.VOLUME_BASE` (CLI `--asha-volume-start-payload-volume-base`, ENV `ASHA_ASHA_VOLUME_START_PAYLOAD_VOLUME_BASE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-control-volume-base`
- **Environment:** `ASHA_ASHA_CONTROL_VOLUME_BASE`

### `ASHA_CONTROL.CODEC`

Codec ID byte of the ASHA Start command payload. 1 is the mandatory G.722 at 16 kHz codec; 0 is reserved by the protocol. The value is written verbatim; the aid rejects unsupported codecs with an AudioStatus error this application does not read. Session restart.

**Default:**

```json
1
```

**Values / validation:** integer 1..255.

- **Canonical name:** `ASHA.STREAM.CONTROL.CODEC` (CLI `--asha-stream-control-codec`, ENV `ASHA_ASHA_STREAM_CONTROL_CODEC`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-control-codec`
- **Environment:** `ASHA_ASHA_CONTROL_CODEC`

### `ASHA_CONTROL.AUDIO_TYPE`

Audio-type byte of the ASHA Start command payload: 0 unknown, 1 ringtone, 2 phonecall, 3 media. Written verbatim. Session restart.

**Default:**

```json
3
```

**Values / validation:** integer 0..3.

- **Canonical name:** `ASHA.STREAM.CONTROL.AUDIO_TYPE` (CLI `--asha-stream-control-audio-type`, ENV `ASHA_ASHA_STREAM_CONTROL_AUDIO_TYPE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-control-audio-type`
- **Environment:** `ASHA_ASHA_CONTROL_AUDIO_TYPE`

### `ASHA_CONTROL.VOLUME`

Volume byte of the ASHA Start command payload: The ASHA attenuation level as one signed byte (-128 muted, -48..0 dB as -128..0). Written verbatim; it does not read or write the Volume characteristic and is unrelated to GATT.VOLUME_VALUE. Session restart.

**Default:**

```json
"0x00"
```

**Values / validation:** one hex byte 00..FF: Two hex digits (either case), optional 0x/0X prefix; the byte is reinterpreted as the protocol's signed value.

- **Canonical name:** `ASHA.VOLUME.START_PAYLOAD.VOLUME` (CLI `--asha-volume-start-payload-volume`, ENV `ASHA_ASHA_VOLUME_START_PAYLOAD_VOLUME`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-control-volume`
- **Environment:** `ASHA_ASHA_CONTROL_VOLUME`

### `ASHA_CONTROL.OTHER_STATE`

Otherstate byte of the ASHA Start command payload. 'auto' derives it per write: 1 when more than one device is connected, else 0. 'connected' always writes 1, 'not_connected' always writes 0. Session restart.

**Default:**

```json
"auto"
```

**Values / validation:** 'auto', 'connected', 'not_connected'.

- **Canonical name:** `ASHA.STREAM.CONTROL.OTHER_STATE` (CLI `--asha-stream-control-other-state`, ENV `ASHA_ASHA_STREAM_CONTROL_OTHER_STATE`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-control-other-state`
- **Environment:** `ASHA_ASHA_CONTROL_OTHER_STATE`

### `ASHA_CONTROL.WRITE_TIMEOUT`

Seconds allowed for one AudioControlPoint write. Expiry is an unconfirmed outcome: The remote state is unknown, the attempt is reported honestly, and any repeat follows RETRY.START_*/RETRY.STOP_* ON_UNCERTAIN, never an automatic immediate resend. Session restart.

**Default:**

```json
10.0
```

**Values / validation:** number 0.1..60.0.

- **Canonical name:** `ASHA.STREAM.CONTROL.WRITE_TIMEOUT` (CLI `--asha-stream-control-write-timeout`, ENV `ASHA_ASHA_STREAM_CONTROL_WRITE_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-control-write-timeout`
- **Environment:** `ASHA_ASHA_CONTROL_WRITE_TIMEOUT`

### `ASHA_CONTROL.RETRIGGER_AFTER_RECONNECT`

True re-issues the current desired Start command for a device that disconnected and connected again while the observed sink stream stayed STREAMING. False (the default) is conservative: After a device-level interruption this application waits for the next real PipeWire state transition instead of resuming on its own, so a deliberate stop is never undone. Either way the retry policies stay bounded by the generation checks; no duplicate commands are issued for one transition. Session restart.

**Default:**

```json
false
```

**Values / validation:** True / False.

- **Canonical name:** `ASHA.STREAM.CONTROL.RETRIGGER_AFTER_RECONNECT` (CLI `--asha-stream-control-retrigger-after-reconnect`, ENV `ASHA_ASHA_STREAM_CONTROL_RETRIGGER_AFTER_RECONNECT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-control-retrigger-after-reconnect`
- **Environment:** `ASHA_ASHA_CONTROL_RETRIGGER_AFTER_RECONNECT`

### `ASHA_CONTROL.REPORT_STATE_EVENTS`

True publishes an AshaStreamControlState event whenever the observed sink stream state or the issued command changes, keeping the observed PipeWire state, the requested command and the write outcome as separate fields (confirmed aid state is always reported as absent because AudioStatus is not subscribed). False silences those events; the writes themselves are unaffected. Session restart.

**Default:**

```json
true
```

**Values / validation:** True / False.

- **Canonical name:** `ASHA.STREAM.CONTROL.REPORT_STATE_EVENTS` (CLI `--asha-stream-control-report-state-events`, ENV `ASHA_ASHA_STREAM_CONTROL_REPORT_STATE_EVENTS`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-control-report-state-events`
- **Environment:** `ASHA_ASHA_CONTROL_REPORT_STATE_EVENTS`

### `ASHA_CONTROL.WORKER_JOIN_TIMEOUT`

Seconds allowed for the engine's own worker-thread join when stream control shuts down (Application.shutdown terminal path and backend restarts). Expiry only logs: A worker still finishing a bounded GATT write is abandoned like every other join in the project, and shutdown continues. The same lifecycle knob class as DBUS.WORKER_JOIN_TIMEOUT, MONITOR.JOIN_TIMEOUT and the scanner join timeout; a wait bound, never a deadline for the in-flight write itself (that remains ASHA_CONTROL.WRITE_TIMEOUT). Session restart.

**Default:**

```json
5.0
```

**Values / validation:** number 0..60.0; 0 does not wait for the worker.

- **Canonical name:** `ASHA.STREAM.CONTROL.WORKER_JOIN_TIMEOUT` (CLI `--asha-stream-control-worker-join-timeout`, ENV `ASHA_ASHA_STREAM_CONTROL_WORKER_JOIN_TIMEOUT`); the registered name above and its own CLI/ENV names stay accepted
- **CLI:** `--asha-control-worker-join-timeout`
- **Environment:** `ASHA_ASHA_CONTROL_WORKER_JOIN_TIMEOUT`

[All configuration sections](README.md) · [Read Me](RECOMMENDATIONS.md)

---

