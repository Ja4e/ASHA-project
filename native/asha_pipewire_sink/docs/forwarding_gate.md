# Runtime-Controlled Audio Forwarding Hold

This document specifies the runtime-controllable **audio forwarding gate**
added to `asha_pipewire_sink`: a Python controller (or anything that can
speak the tiny control protocol) can temporarily stop audio from reaching the
ASHA hearing aids **while the virtual PipeWire sink stays active and any
media player keeps playing**. The intended use is coordinating audio delivery
with ASHA stream recovery (stop / close / restart) performed through the
project's existing mechanisms.

- The gate is an **audio delivery control**, not an ASHA protocol command.
  Holding audio does not send ASHA Stop; releasing audio does not send ASHA
  Start. The ASHA lifecycle (`Device::StreamStart/StreamStop`, `Side::Start/
  Stop`, reconnection, etc.) is untouched by the gate.
- Holding never deactivates the PipeWire stream, never destroys or recreates
  the virtual sink, and never disconnects Bluetooth.

## User-visible behavior

```
FORWARDING ENABLED (default):  audio follows the existing PipeWire→ASHA path.
FORWARDING HELD:               the PipeWire sink keeps running and receiving
                               audio, but audio is discarded instead of being
                               forwarded to the ASHA device.
```

While held, the periodic statistics line (one per second when a device is
connected) shows the state and the number of discarded frames:

```
Ring Occupancy: 2 High: 3 Ring Dropped: 0 Total: 4 Adapter Dropped: 0 Total: 1
Silence: 0 Total: 512 Gate: HELD Gate Dropped: 150 Total: 150 Rssi: -42, -44
```

Log lines emitted (event level, never per frame):

- `Forwarding HELD (control request, generation N). ...` — hold engaged.
- `Forwarding RELEASED (control request, generation N). ...` — hold released.
- `Control request rejected: unknown command '...'` — a request was refused.
- `Removing stale control socket ...` / `Control socket ... is owned by
  another process` — socket takeover decisions.
- `Control client sent an overlong line; closing connection.` — IPC misuse.
- `Control client read/write failed: ...` — IPC failures.

## The control interface

### Socket

- Default location: `$XDG_RUNTIME_DIR/asha_pipewire_sink/control.sock`
  (created automatically, including the parent directory, with 0700
  permissions on directories and 0600 on the socket itself — same-user only,
  never a network listener).
- Override with the config item `control_socket` (CLI `--control_socket
  <path>`, also accepted in the config file / written by `Config::Write`).
  The special value `none` disables the control interface entirely.
- If another live sink instance already owns the socket path, the new
  instance disables its control interface with a warning instead of stealing
  the socket. A stale socket file (no listener behind it) is removed and
  re-bound.
- The sink keeps running even if the control interface cannot be created.

### Protocol

Line-based over a unix stream socket. One request line, one response line.
Commands are case-insensitive; surrounding whitespace is ignored.

| Request    | Response (success)          | Meaning                                   |
|------------|-----------------------------|-------------------------------------------|
| `HOLD`     | `OK HELD GEN <n>`           | Engage the hold (idempotent).             |
| `RELEASE`  | `OK OPEN GEN <n>`           | Release the hold (idempotent).            |
| `STATE`    | `OK HELD GEN <n>` / `OK OPEN GEN <n>` | Query the native gate state.    |
| `PING`     | `OK PONG`                   | Liveness check.                           |
| `STREAM`   | `OK STREAM <state> GEN <n> DEVICES <k>` | Query the ASHA stream lifecycle (see below). |
| `RESTART`  | `OK RESTART <result> GEN <n>` | Restart the ASHA stream through the sink's own lifecycle (see below). |

Errors: `ERR UNKNOWN_COMMAND`, `ERR EMPTY`, `ERR NO_STREAM_CONTROL`
(`STREAM`/`RESTART` on a server built without stream control), `ERR LINE_TOO_LONG` (line >
128 bytes; the connection is closed after this one). Requests are
acknowledged only after the state change has completed, so an `OK` answer
means the gate really is in that state at the native handoff boundary
(subject to the in-flight boundary below).

A request sent without a trailing newline followed by closing the connection
is still processed (the server treats EOF/hangup as end-of-request). Multiple
requests may be pipelined in one write; responses come back in order.

### Stream control: `STREAM` and `RESTART`

These two commands expose the sink's own ASHA lifecycle. They do not touch
the forwarding gate, the PipeWire stream or the Bluetooth connection, and
the gate commands do not touch them.

`STREAM` is a pure query. `<state>` is one of:

| State | Meaning |
|-------|---------|
| `NONE` | No device is connected. |
| `STOPPED` | Every device is stopped. |
| `STARTING` | At least one device is starting, stopping or restarting. |
| `STREAMING` | Every device is streaming: all sides accepted ASHA Start and sent an AudioStatus notification with status OK, and `Device::Start()` re-initialised the encoder and the sequence counter. |
| `MIXED` | Devices are in different settled states. |

`GEN` is the **stream generation**: a monotonic counter increased each time
a device completes a (re)start (a removed device's count is kept, so the value
never goes backwards). A value greater than one read earlier proves that a NEW
stream session became ready after that point, independent of the state
string. `DEVICES` is the number of connected devices.

`RESTART` runs the sink's **existing** restart sequence (the one
`Device::AddSide` already uses for a device that is streaming when another
side connects) on every device: ACP Stop on every side, then, once all sides
are stopped, ACP Start on every side with the AudioStatus acknowledgement
awaited, then `Device::Start()`. It only *initiates* the sequence; readiness is
observed with `STREAM` (state `STREAMING` and a generation greater than the one
read before the request). `<result>` is:

| Result | Meaning |
|--------|---------|
| `ACCEPTED` | A stop/start sequence was initiated (a stopped device is simply started). |
| `ALREADY` | A start, stop or restart is already in progress, or a state change is queued; nothing was done. Never a second ACP Start. |
| `NONE` | No device is connected. |

`GEN` is the generation when the answer was produced. `RESTART` does not look
at the PipeWire state: the caller decides when a restart is wanted. A stop
write that fails (status false) still leaves the side stopped, so the restart
proceeds to the start instead of hanging; a start the device refuses keeps
being retried by the existing start path, and the generation only advances
when a start is acknowledged.

What `STREAMING` means and does not: it is the protocol's own acknowledgement.
It does not prove that audio is audible, and a device that never acknowledges
Start never reaches it.

### Stream-state events: `SUBSCRIBE` and `EVENT`

Instead of polling `STREAM`, a client can subscribe to stream-state changes
and be notified when the lifecycle actually moves. The subscription lives on
its **own connection** to the control socket (the server supports several
simultaneous clients), so the command grammar above -- strictly one request
to one response -- is unchanged for every existing client, and an
asynchronous `EVENT` line can never be confused with a command response: it
starts with the literal token `EVENT `.

| Request        | Response (success)      | Meaning                                        |
|----------------|-------------------------|------------------------------------------------|
| `SUBSCRIBE [V1]` | `OK SUBSCRIBED PROTO 1` + snapshot event | Register THIS connection for stream-state events. |
| `UNSUBSCRIBE`  | `OK UNSUBSCRIBED`       | Remove the subscription; the connection stays. |

Errors: `ERR NO_STREAM_CONTROL` (no stream control), `ERR ALREADY_SUBSCRIBED`
(the connection is already subscribed), `ERR NOT_SUBSCRIBED` (UNSUBSCRIBE
without a subscription), `ERR UNSUPPORTED_PROTO <v>` (an unknown protocol
version was requested). A bare `SUBSCRIBE` means `V1`, the current version.

Event lines:

    EVENT V1 SEQ <seq> STREAM <state> GEN <gen> DEVICES <k>
    EVENT V1 SEQ <seq> SHUTDOWN

`<state>`/`<gen>`/`<k>` are exactly the values the `OK STREAM` response
reports (same state machine, same generation counter -- no second counter
exists). `<seq>` is per-subscription and monotonically increasing without
gaps; the snapshot is seq 1. The terminal `SHUTDOWN` line is best effort
while the sink is being destroyed; the connection close (EOF) that follows
remains the authoritative shutdown signal, so a consumer treats SHUTDOWN and
EOF identically: as unavailability, never as readiness.

The snapshot is atomic with the subscription: `OK SUBSCRIBED` and the seq-1
event are produced in the same main-loop dispatch in which the connection is
registered. Every state change reaches publication through the control
server's own main-loop source: the state owners notify it from wherever the
transition happened -- the main loop thread (D-Bus/GATT callbacks, device
set changes, control-socket RESTART; the PipeWire thread's
`pw::Stream` state changes reach `Device::StreamStart()/StreamStop()`,
which marshal the request onto the main loop before any state changes
(`Device.hh`, "Threading")) -- and the server marshals the publication
onto the main loop
(loop-thread notifications snapshot the view at notification time;
PipeWire-thread notifications have the view derived on the loop thread at
publish time). Any transition is therefore either already inside the
snapshot or arrives as a later event -- no lost wakeup is possible, and
`ViewStream()` never runs off the main loop. A successful subscription is
NOT readiness: the consumer evaluates the snapshot and every event against
its own baseline (`STREAMING` and `GEN > baseline`); a `STREAMING` event
with an older generation is stale and is never sufficient.

Events are published by the state owners at the authoritative transition
points of the state machine (device start/stop/restart, the `Start()`
readiness point with its generation bump, side add/remove including the
generation advance when a device disappears). There is no timer and no
polling behind them -- each notification contributes one publish job, and
a job whose view was not snapshotted at notification time (PipeWire-thread
notifications) is derived once at publish time. Consecutive events with an
identical `(state, generation, devices)` view are not re-emitted.

Slow subscribers: events append to the connection's output buffer, which the
normal non-blocking write path drains. If a subscriber stops reading and its
buffer would grow past 8 KiB, the server disconnects it -- a client that
fell behind cannot trust its event stream any more and must reconnect,
resubscribe, and re-evaluate against a fresh snapshot. No subscriber can
ever block a state transition or the audio path.

### Python client

`python/asha_forwarding_control.py` (standard library only, asyncio):

```python
from asha_forwarding_control import AshaForwardingController

controller = AshaForwardingController.default_path()   # or explicit path
await controller.connect()

state = await controller.hold_forwarding(True)    # -> GateState(held=True, generation=1)
# ... audio stops reaching the hearing aids; sink stays up ...
state = await controller.hold_forwarding(False)   # -> GateState(held=False, generation=2)
state = await controller.query_state()            # verify the native state
await controller.ping()
await controller.close()
```

- Every request returns the post-request `GateState(held, generation)` so
  Python verifies the native state instead of trusting a local assumption.
- Requests are idempotent; the generation only changes on real transitions.
- Failures raise `ControlError` (timeout, connection dropped, request
  rejected) or `ControlUnavailableError` (socket missing/refused) /
  `ProtocolError` (unparseable answer). A timeout drops the connection so the
  next request starts clean; it does **not** change the native gate state.
- Concurrent asyncio tasks are serialized through one lock per controller;
  multiple controllers/connections are serialized by the sink's main loop.
- A runnable example lives in `python/example_hold.py`; client unit tests in
  `python/test_asha_forwarding_control.py` (`python3 test_asha_forwarding_control.py`).

Event-driven consumers use `StreamEventSubscriber` from the same module on a
SECOND connection (the command controller above stays untouched):

```python
from asha_forwarding_control import StreamEventSubscriber

sub = StreamEventSubscriber(socket_path)
snapshot = await sub.subscribe()          # the atomic initial state
event = await sub.next_event()            # each stream-state change
await sub.unsubscribe()                   # or just close()
await sub.close()
```

- `subscribe()` returns the snapshot as a `StreamEvent` (`state`,
  `generation`, `devices`, per-subscription `seq`); `state is None` marks
  the terminal `SHUTDOWN` event. A sink without the event protocol raises
  `StreamControlUnsupportedError` from `subscribe()` -- callers must fail
  explicitly, never silently poll.

### Low-level example (shell)

```
$ socat - UNIX-CONNECT:$XDG_RUNTIME_DIR/asha_pipewire_sink/control.sock
HOLD
OK HELD GEN 1
STATE
OK HELD GEN 1
RELEASE
OK OPEN GEN 2
```

Subscribe from a second connection (one subscription per connection):

```
$ socat - UNIX-CONNECT:$XDG_RUNTIME_DIR/asha_pipewire_sink/control.sock
SUBSCRIBE
OK SUBSCRIBED PROTO 1
EVENT V1 SEQ 1 STREAM STREAMING GEN 3 DEVICES 2
EVENT V1 SEQ 2 STREAM STOPPED GEN 3 DEVICES 2
```

## Semantics and guarantees

### When does a hold become effective?

`HOLD` is processed on the sink's glib main loop. The acknowledgment is sent
only after `ForwardingGate::Hold()` completed. At that moment:

1. `Device::SendAudio()` — the **single choke point** through which every
   buffering algorithm hands audio to the ASHA transport — refuses all
   further frames. Its final gate check and the complete transport write run
   under `ForwardingGate::WithOpenGeneration()`, the same short mutex that
   `Hold()`/`Release()` take, so a hold can never slip between a frame's
   final check and its send.
2. The gate generation has been bumped, so **every frame already sitting in
   any queue is permanently stale**: it can never pass the generation check
   again, even after a later release.
3. The buffer algorithms discard incoming audio at the source (the PipeWire
   data callback gets no buffer), so nothing new is queued while held.
4. Silence synthesis (used by the buffering algorithms to keep the stream
   warm) is also suppressed while held: nothing at all reaches the transport.

**In-flight boundary (documented honestly):** a frame that was already past
the final gate check when the request arrived may still complete its write to
the Bluetooth transport. At most **one frame per device** can be in that
state; it cannot be retracted. After the ack, no subsequent frame escapes.
Every buffered frame additionally carries the gate generation captured when
it entered its buffer or queue slot, and `Device::SendAudio()` re-validates
that generation under the send-serialization mutex: a frame stamped before a
hold is rejected even after the gate has been released again — a
HOLD→RELEASE cycle between a buffer's early check and the final send can no
longer leak a stale frame (`test_buffer_threaded_stale_frames_cannot_leak`,
`test_buffer_threaded_rapid_toggle`, and the generation-rejection case in
`test_gate_transitions`).

### What happens to queued audio?

- `BufferThreaded` (default algorithm): ring slots carry the gate generation
  captured when the frame was queued. The delivery thread only sends frames
  whose generation matches the current one. Since the generation increments
  on **every** hold **and** release, pre-hold and during-hold frames can
  never match again. Queued-but-stale frames are drained and counted in
  `Gate Dropped`.
- `BufferPoll`: same generation stamping; `Flush()` discards stale frames
  instead of sending them, and a held gate drains the ring without touching
  the transport.
- `BufferNone`, `BufferTimed`: no queue beyond the single frame being sent;
  `NextBuffer()` stamps the frame with the current generation, and the
  generation-carrying choke point in `Device::SendAudio()` re-validates it
  under the send-serialization mutex, which covers them completely.

There is no accumulation: the ring never grows (it is bounded by design),
incoming audio is refused while held, and stale frames are actively drained.

### Encoder, sequence numbers, protocol state

**Nothing is reset.** The G.722 encoder state, `m_audio_seq`, and all ASHA
side state are left exactly as they were. While held, frames are discarded
*before* encoding, so the encoder simply pauses. On release it continues
producing a continuous G.722 stream from where it stopped. This is identical
to the project's existing behavior when a frame is dropped because the
adapter is busy (frames are skipped, the seq counter only advances on
successful writes, and the devices resynchronize), so holding and releasing
does not introduce any new stream characteristics.

### Coordination with ASHA Start/Stop

The gate is deliberately independent of the ASHA lifecycle so the controller
can make its own decisions:

1. `hold_forwarding(True)`.
2. If the recovery procedure requires it, stop/close the ASHA stream using
   the project's existing mechanisms (e.g. what `Device::StreamStop()`
   triggers over the ASHA status characteristic — via bluez/GATT tooling
   outside this feature).
3. Perform the recovery or restart.
4. Verify that the stream is ready **using the strongest confirmation
   available**. With stream control (`STREAM`/`RESTART`) that is the sink's own
   acknowledgement: `STREAM` reports `STREAMING` with a generation newer than
   the one read before the restart. Important limitation: even that means the
   hearing aids accepted ASHA Start with status OK, not that audio will
   render. The gate stays an independent control and the release decision
   belongs to the controller.
5. `hold_forwarding(False)` — fresh audio only.
6. Audio resumes.

If recovery fails, nothing releases the gate automatically: there are no
timeouts, retries, or hidden state changes on the native side. Forwarding
stays held until the controller explicitly releases it or performs another
deliberate action. Likewise, no automatic restarts, reconnections, or
PipeWire changes are part of this feature.

### Concurrency and shutdown

- Readers (PipeWire data thread, delivery threads) use one wait-free atomic
  snapshot (`ForwardingGate::View()`); they never block, wait for Python,
  take locks, or allocate. The generation and the held flag live in a single
  atomic word so a reader never sees a torn (held, generation) pair.
- `Hold()`/`Release()` are lock-free CAS loops; in production only the main
  loop calls them, which also serializes them with every control request.
  Rapid alternation and racing callers converge without corruption (see
  `test_gate_concurrent_toggles`).
- Control requests are serialized by the main loop. Multiple concurrent
  connections are safe; malformed input is bounded (128-byte lines, capped
  buffers) and cannot wedge the sink.
- Client writes use `MSG_NOSIGNAL` so a vanished client cannot kill the sink
  via SIGPIPE.
- Shutdown: the destructor stops accepting requests, removes its main loop
  sources, closes all client connections (clients see EOF), and unlinks the
  socket file. If the main loop is running on another thread, the teardown is
  queued onto that loop and waited for, so no dispatch can touch freed state.
  Outstanding (mid-line) requests at shutdown are dropped; the client sees
  EOF and knows the result is unknown. The gate state itself is untouched by
  shutdown — a held gate dies held, with the process.
- A stream restart overlapping with held audio is safe: `SendAudio` refuses
  frames regardless of `m_state`, and the gate never participates in the
  ASHA state machine.

### What is NOT guaranteed

- Real-hardware behavior (hearing aids actually resuming cleanly, battery
  behavior during holds, adapter quirks) requires testing with real devices
  and a real PipeWire/BlueZ stack. The automated tests cover the gate logic,
  the buffer algorithms, and the IPC with mocks and a real unix socket, not
  the radio.
- A successful `RELEASE` ack means the gate is open and fresh frames are
  being accepted — it does not mean the hearing aids are resynchronized;
  that depends on the ASHA stream being up, which is the controller's
  responsibility (see above).
- The one-frame in-flight boundary described above.

## Source map

| File | Role |
|------|------|
| `asha/ForwardingGate.hh` | The gate: packed (generation, held) atomic, Hold/Release/View, and `WithOpenGeneration()` send serialization. |
| `asha/Buffer.hh` / `Buffer.cxx` | Gate wiring into every buffering algorithm, `GateDropped` stat. |
| `asha/BufferThreaded.hh` | Generation-stamped ring + gate-aware delivery thread (default algorithm). |
| `asha/BufferPoll.hh` | Generation-stamped ring + gate-aware flush. |
| `asha/BufferNone.hh`, `asha/BufferTimed.cxx` | Gate checks for the queue-less algorithms. |
| `asha/Device.cxx` | Choke point: `SendAudio()` re-validates the frame generation and refuses frames while held (serialized against Hold/Release). |
| `asha/Asha.cxx` | Owns the gate, passes it to every pipeline, aggregates stats; implements `StreamControl` (aggregated stream view, restart over every device). |
| `asha/StreamControl.hh` | `StreamView`, `RestartResult` and the `StreamControl` interface the control server drives. |
| `asha/Device.hh/.cxx` | `Restart()` (the existing AddSide restart sequence on demand) and the stream generation counter. |
| `asha/ControlServer.hh/.cxx` | Unix socket control interface (glib main loop): gate commands plus `STREAM`/`RESTART`. |
| `asha/Config.cxx` | `control_socket` config item + help text. |
| `pipewire_sink.cxx` | Starts the control server; stats line shows `Gate:` and `Gate Dropped:`. |
| `asha/unit/test_Gate.cxx` | Gate, buffer algorithms, Device choke point tests. |
| `asha/unit/test_ControlServer.cxx` | Socket protocol/IPC tests (real sockets, fake gate, scripted stream control). |
| `asha/unit/test_Device.cxx` | State machine tests, including `Restart()` and the generation counter. |
| `python/asha_forwarding_control.py` | asyncio client. |
| `python/test_asha_forwarding_control.py` | Client unit tests (fake server over real unix sockets). |
| `python/example_hold.py` | Usage example. |

## Testing notes

- `test_Device` (pre-existing) continues to pass unchanged.
- Concurrency tests use deterministic primitives: a mock transport that can
  block *inside* `SendAudio` freezes the delivery thread at a known point,
  condition variables with deadlines, and bounded polling waits — no
  arbitrary sleeps are load-bearing.
- One preserved quirk worth knowing: the historical startup flush in
  `BufferThreaded::DeliveryThread` treats a successful send as a stop
  condition (inverted check, pre-existing). It is left byte-for-byte as it
  was to keep normal forwarding behavior unchanged; the tests document and
  work around it.
