# Forwarding hold: coordinating ASHA stream recovery with asha_pipewire_sink

This document describes the FORWARDING_HOLD feature: how the Python ASHA
Manager coordinates the `asha_pipewire_sink` forwarding gate with the ASHA
stream-control engine so that an ASHA stream can be closed and re-established
**without the user pausing and resuming their media player**.

## Which sink supports what

FORWARDING_HOLD talks to the sink over the sink's own local control socket
(`--control_socket`). Three kinds of sink exist:

| Sink | Gate (HOLD/RELEASE) | Stream control (STREAM/RESTART) | Recovery |
| --- | --- | --- | --- |
| **Internal** (`ASHA.SINK_SOURCE=internal`, the copy bundled in `native/asha_pipewire_sink`) | yes | **yes** | native restart, readiness from the sink |
| External sink that is a gate-only fork | yes | no | GATT Start, weaker readiness (see below) |
| External upstream sink (the default clone of `APP.REPO_URL`) | no (no control socket) | no | not available: every hold fails under `ON_HOLD_FAILURE` |

`ASHA.SINK_SOURCE=external` (the default) is the outside repository cloned
through `APP.REPO_URL`, exactly as before this feature existed. See
[vendored_sink_source.md](vendored_sink_source.md) for how the two sources are
selected, built and kept apart. The feature itself is off by default
(`FORWARDING_HOLD.ENABLED=false`); with it off nothing contacts a control
socket.

## The problem this removes

The sink starts the ASHA stream natively, and the stream-control engine
(`bluetooth/asha_control.py`, the `ASHA_CONTROL` settings) additionally writes
the ASHA AudioControlPoint **Stop** and **Start** commands to the aids from
the observed PipeWire state of the sink (parsed from its stdout):

```
sink reports PAUSED    -> (min-pause window) -> Stop written to the aids
sink reports STREAMING -> Start written to the aids
```

Two things followed from that:

1. The Python Stop is a GATT write. The sink's own lifecycle (`Device` /
   `Side` state, the encoder, the audio sequence counter) never learns about
   it, so after a Stop the sink still believes it is streaming and keeps
   encoding audio for an aid that has closed its stream.
2. The only trigger for a new Start was a *transition* into `STREAMING`. If
   the aids' streams went away while the player kept playing, the sink stayed
   in `STREAMING`, no transition was ever reported, and nothing re-armed the
   stream. The way out was a manual `STREAMING -> PAUSED -> STREAMING` round
   trip in the player. That manual round trip is exactly what this feature
   removes.

## What the integration adds

Everything lives inside the existing architecture: one engine worker, one set
of retry policies, one generation/staleness mechanism, one control socket (the
sink's own). There is no parallel lifecycle manager.

1. **The forwarding gate**, held *before* the existing Stop and kept held
   until the stream is confirmed ready (`process/forwarding_gate.py`,
   `ForwardingGateCoordinator`, a thin acknowledged bridge over the sink's own
   client `process/asha_forwarding_control.py`).
2. **A native stream restart with a real readiness signal** (bundled sink
   only): the control commands `RESTART` and `STREAM`. `RESTART` makes the
   sink run **its own existing restart sequence** (the one `Device::AddSide`
   already uses for an already-streaming device): ACP Stop on every side,
   then, once all sides are stopped, ACP Start on every side with the
   AudioStatus notification awaited, then `Device::Start()` (encoder reset,
   sequence counter back to 0). `STREAM` reports the aggregated state
   (`NONE/STOPPED/STARTING/STREAMING/MIXED`), the device count and a
   **stream generation** that increases each time a device completes a
   (re)start. It is idempotent: a restart already in flight answers
   `ALREADY` and never produces a second ACP Start.
3. **An explicit recovery operation**, `AshaStreamControlEngine.request_stream_recovery()`
   (on `BluetoothManager.request_stream_recovery()`), and an explicit Start
   dispatch, `request_start()` (`request_asha_start()`), that run without
   waiting for a playback transition. They never synthesize a
   `PAUSED`/`STREAMING` notification, never pause the player, never touch the
   PipeWire stream and never restart the sink process.
4. **An automatic trigger**, `FORWARDING_HOLD.AUTO_RECOVER` (off by default),
   for the case the manual workaround existed for.

The media player keeps playing and the PipeWire sink stays active and
`STREAMING` throughout.

## The recovery sequence

```
hold (acknowledged) ─> existing Stop dispatch per device ─> RESTART ─> wait for STREAM ready ─> release
```

1. **Hold.** The coordinator sends `HOLD` and requires the sink's
   acknowledgement. It also records the sink's current stream generation as
   the **baseline**. The Stop is only written after the acknowledgement.
2. **Stop.** The existing per-device AudioControlPoint Stop (RETRY.STOP_*
   policies, staleness checks, all unchanged), through the existing
   `ASHA_CONTROL` path.
3. **Restart (native).** `RESTART`: the sink performs the real ACP Stop/Start
   with status acknowledgement itself. **No Start is written from Python**, so
   there is never a duplicate Start.
4. **Readiness.** Event-driven by default (`FORWARDING_HOLD.READY_MODE='events'`):
   the coordinator subscribes to the sink's persistent stream-state events
   (SUBSCRIBE on a dedicated control-socket connection; the subscription and
   its initial state snapshot are atomic, so no transition can be lost) and
   wakes when the sink itself reports the transition. The stream is ready only
   when the sink reports `STREAMING` **and a stream generation greater than the
   baseline**; a stale `STREAMING` event from before the close can never
   satisfy that. `READY_TIMEOUT` bounds the whole wait. The legacy behavior --
   polling `STREAM` every `READY_POLL_INTERVAL` -- survives only as the
   explicitly selected `READY_MODE='poll'`, is reported in the log, and is
   never a silent fallback: on a sink without the event protocol the wait
   fails explicitly and the gate stays held.
5. **Release.** `RELEASE`, only through `release_if_current` (below), and the
   sink's acknowledgement is required. The sink discards every frame captured
   while held, so only fresh audio resumes.

With `RESTART_VIA=gatt` (or `auto` on a gate-only sink) step 3 is the existing
per-device Start write and step 4 is the Start write completing with response.

### What "ready" means, and what it does not

Native readiness is the protocol's own acknowledgement: every side accepted
ASHA Start and answered with an AudioStatus notification of status OK, and the
sink completed its restart. It does **not** prove that audio is audible, and
nothing in this project can. The GATT readiness (`RESTART_VIA=gatt`) is
weaker: an accepted Start write means the command was delivered, nothing more.
Hardware-dependent behaviour, in particular whether a given aid accepts a
fresh Start after a Stop without further resynchronisation, must be verified
with real devices and is outside every automated test.

## When the hold is armed

`FORWARDING_HOLD.ENGAGE`:

- `recovery` (default): only the explicit recovery (and the automatic trigger)
  holds. Observed pause/resume cycles behave exactly as before.
- `all-stops`: additionally every observed pause-driven Stop is preceded by an
  acknowledged hold. On the next observed `STREAMING` the Start is the native
  restart (native mode: no GATT Start is written) or the GATT Start (gatt
  mode), and the gate is released only on readiness. This requires the
  `ASHA_CONTROL` start and stop dispatch and is rejected at startup otherwise.

## The automatic trigger

`FORWARDING_HOLD.AUTO_RECOVER=true` runs the recovery on its own in exactly
the case that needed the manual workaround: the stream is left closed while
PipeWire is still `STREAMING`, so no transition will ever arrive. Two events
qualify:

- a Start dispatch of the engine ended failed or unconfirmed while the
  observed state is still `STREAMING`;
- a recovery attempt did not reach readiness (restart not acknowledged,
  timeout, unreachable sink).

Each recovery is scheduled `AUTO_RECOVER_DELAY` seconds later and runs only if
nothing newer happened (the engine generation is unchanged and the observed
state is still `STREAMING`). At most `AUTO_RECOVER_MAX_ATTEMPTS` run per
episode; the episode ends with a successful release or the next real playback
transition (which also cancels a pending attempt), and shutdown cancels it too.
After the last attempt the gate stays held and the failure is logged; nothing
retries without bound. The retry waits until the worker is idle before
requesting, because a request made while the failing dispatch is still
finishing would be coalesced into it and silently lost.

Not covered automatically: a device that reconnects while the player streams.
`ASHA_CONTROL.RETRIGGER_AFTER_RECONNECT` keeps handling that case as before.

## The pause-driven triggers

Two independent switches (both off by default, session restart) run the same
recovery from pause events. Neither adds a second restart path: both call the
engine's `request_stream_recovery` machinery, so hold, Stop, restart, the
readiness wait and the release behave exactly as above.

- `ASHA_CONTROL.RESTART_AFTER_STOP`: after an ordinary pause-driven Stop
  dispatch in which every targeted device's write was acknowledged, one
  recovery is requested. Failed, uncertain, cancelled or superseded Stops (and a
  Stop whose generation or observed `PAUSED` state no longer stands) request
  nothing. The recovery's own Stop is not a dispatch of this kind, so a failing
  restart cannot trigger itself. The recovery repeats the Stop; that is the
  price of reusing the one recovery operation unchanged.
- `ASHA_CONTROL.RESTART_ON_STREAMING_TO_PAUSED`: the recovery is requested when
  the sink reports `PAUSED` right after `STREAMING`, replacing the plain Stop
  for that pause (the recovery contains its own) and not waiting for
  `STOP_MIN_PAUSE_SECONDS`. The first `PAUSED` of a reader session, a repeated
  `PAUSED`, a `PAUSED` after the observed state was cleared by a sink restart
  decision, and every other transition request nothing. With the dispatch
  switches off the request is rejected and the ordinary handling applies.

When both are on, the pause-driven recovery replaces the plain Stop, so the
Stop-triggered one never sees an ordinary Stop for that pause: one recovery per
pause. A genuinely new `STREAMING` to `PAUSED` while a recovery is still running
supersedes it: the single worker finishes the write already in flight, the older
recovery stops at its next staleness check without releasing, and the newer one
owns the gate. A `STREAMING` that arrives while a recovery runs adds no Start of
its own; the recovery's confirmed readiness releases once.

Both only queue work; the reader thread never waits for a write or for the
sink. They are captured with the rest of `ASHA_CONTROL` per session, so a change
takes effect at the next session (there is no live reload).

## What a hold guarantees, and what it does not

The gate lives in the native sink at the `Device::SendAudio` choke point: the
sink keeps consuming PipeWire audio, but discards it before encoding and
delivery while held.

- After the sink acknowledges `HOLD`, no **new** audio reaches the ASHA
  delivery path. Frames already handed to the Bluetooth transport before the
  hold may still be in flight and cannot be recalled (the sink's
  `docs/forwarding_gate.md` states that boundary).
- Audio captured while held is discarded, never queued, so releasing resumes
  with fresh audio only.
- A hold the sink did not acknowledge is a **failure**, never silently assumed.

### Why a second virtual sink is not used

A second PipeWire sink above `asha_pipewire_sink` would reproduce what the
gate already provides (a sink that stays active while its audio is discarded)
at the cost of a second routing layer: another default-sink decision, another
chance of loops or doubled playback, and still no signal about the ASHA
stream. The gate discards in the same process that owns the stream, which is
why it was reused and nothing was added.

## Why the release cannot race a newer close

The coordinator serializes every `HOLD` and `RELEASE` round trip behind one
operation lock and counts **epochs**: each acknowledged hold starts a new one.
An engine path releases with `release_if_current(token, guard)`:

- the token is the hold epoch the operation started under; a newer hold makes
  it stale and **nothing is sent** to the sink;
- the guard is the operation's own currency check (generation unchanged,
  recovery still in flight, not shut down), re-evaluated **under the operation
  lock immediately before the wire request**;
- a hold from a newer close queues behind an in-flight release, so the wire
  order is RELEASE then HOLD and the sink always ends up held for the newer
  close.

The only window left is the instant between the guard and the send. The newer
Stop cannot have been *written* in it (one worker thread dispatches), and a
pause that supersedes the operation then simply holds again.

## Failure policies

- `ON_HOLD_FAILURE = abort` (default): a hold that cannot be acknowledged
  skips the Stop (or the recovery before its stop phase) and reports it as
  failed. Audio keeps flowing instead of running into a closing stream.
  `RESTART_VIA=native` against a sink without stream control, or an
  unreachable sink, is a hold failure.
- `ON_HOLD_FAILURE = proceed`: deliberate opt-in to write the Stop anyway
  after logging the failed hold; the recovery then falls back to the GATT Start
  and never opens or closes the gate.
- A failed, timed-out, unreachable or superseded recovery **never releases**
  the gate; it stays held until a later successful attempt (the next
  automatic attempt, an explicit request, or the next observed Start in
  `all-stops`). There is no unconditional `finally: release()` anywhere.
- `RELEASE_ON_SHUTDOWN` (default on) releases once at shutdown, but only when
  the sink reports the stream ready; a stream that is not confirmed ready is
  left held (the sink may outlive the manager). On a gate-only sink, where
  readiness cannot be observed, it keeps the earlier behaviour (release).

## Configuration

All keys live in the `FORWARDING_HOLD` group (`docs/config/forwarding_hold.md`,
`CONFIGURATION.md`). The sink must have been started with the same
`--control_socket` path as `FORWARDING_HOLD.SOCKET_PATH` (empty selects the
sink's default path).

Bundled sink, recovery on demand:

```json
{
  "ASHA": { "SINK_SOURCE": "internal", "AUTO_BUILD": true },
  "ASHA_CONTROL": { "ENABLED": true },
  "FORWARDING_HOLD": { "ENABLED": true }
}
```

Fully automatic (hold around every pause, native restart on resume, automatic
recovery of a stream left closed while playing):

```json
{
  "ASHA": { "SINK_SOURCE": "internal", "AUTO_BUILD": true },
  "ASHA_CONTROL": { "ENABLED": true },
  "FORWARDING_HOLD": {
    "ENABLED": true,
    "ENGAGE": "all-stops",
    "AUTO_RECOVER": true
  }
}
```

Triggering a recovery by hand (any thread):

```python
bt_manager.request_stream_recovery(source='gui')
bt_manager.request_asha_start(source='gui')   # only (re)issue Start while streaming
```

## Lifecycle and races

- **Serialization**: a recovery is one generation-stamped job on the same
  latest-wins worker queue as every Start/Stop dispatch; concurrent
  `request_stream_recovery()` calls coalesce into one operation.
- **Supersession**: an observed PAUSED, a newer request, a reader-session
  boundary or shutdown invalidates a queued or running recovery. It stops
  where it stands, including inside the readiness wait, and does not release.
- **Device changes**: a device that disconnects mid-recovery is skipped
  (never receives a stale write). If the sink loses its device the stream never
  reports ready and the gate stays held; after the device returns, the next
  recovery takes a fresh baseline and succeeds.
- **Sink process restart**: the socket disappears; the next request fails
  honestly, the local gate knowledge resets to unknown, the stream capability is
  re-probed on the next connection, and reconnects are paced by
  `RECONNECT_COOLDOWN` (operations are request-driven; there is no tight
  reconnect loop).
- **A restart that completes after its timeout**: the sink finishes the stream
  later and the generation advances; the next attempt (or automatic retry)
  takes a fresh baseline first, and a late release can only come from an
  operation whose token and guard are still current.
- **Shutdown**: `begin_shutdown()` rejects new work, cancels a pending
  automatic recovery and wakes any readiness wait; `shutdown()` joins the worker
  and the coordinator performs the bounded shutdown release described above.
  Nothing blocks the GTK main loop on the control socket and no path deadlocks
  on a pending hold, release or wait.

## Tests and their limits

- `test_forwarding_native_recovery.py`: engine-level sequence, readiness,
  token and guard behaviour, all-stops flow, hold-failure policy and
  automatic recovery with a scripted native gate; coordinator-level behaviour
  against a real AF_UNIX fake sink speaking STREAM/RESTART.
- `test_forwarding_hold_integration.py` and
  `test_forwarding_gate_coordinator.py`: the gate-only (GATT) paths.
- Native: `native/asha_pipewire_sink/asha/unit/` (`test_Device` for the restart
  sequence and generation counter, `test_ControlServer` for the protocol) and
  the sink client's own tests.

No automated test claims real-hearing-aid verification. Real Bluetooth, real
PipeWire and real aids were not available. The built sink binary was compiled
and its unit tests run, but it could not be started against a BlueZ system bus
in the development environment, so the full socket path of the real binary is
also unexercised.
