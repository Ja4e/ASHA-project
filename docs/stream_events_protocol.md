# Stream-State Event Subscription Protocol (SUBSCRIBE / EVENT)

Design record for replacing periodic `STREAM` polling with a persistent,
event-driven readiness notification mechanism.  This document is the
implementation contract; the user-facing protocol documentation lives in
`docs/forwarding_gate.md` (native repo) and `docs/forwarding_hold.md`
(manager repo), which are updated with the same rules.

## 0. Requirements recap (from the task)

- The manager must learn about stream-state changes by notification, not by
  repeatedly sending `STREAM`.
- Preserve the recovery guarantee: readiness = state `STREAMING` with a
  stream generation newer than the baseline captured before the restart.
- No lost-wakeup race between subscribing and waiting.
- Command responses must never be confusable with asynchronous events.
- Slow/disconnected subscribers must never stall the sink's audio path or
  its state transitions.

## 1. Chosen transport: a dedicated persistent subscription connection

The event subscription runs on its **own connection** to the *existing*
control socket (`$XDG_RUNTIME_DIR/asha_pipewire_sink/control.sock`).  The
command connection (HOLD/RELEASE/STATE/PING/STREAM/RESTART) is untouched.

Rationale (measured against the alternatives):

- The current protocol's grammar is strictly *one request line -> one
  response line*, and the Python command client is built around read-after-
  write with a request lock.  Multiplexing async events into that stream
  would retroactively make every existing response read ambiguous for any
  client that ever subscribes on the same connection (including third-party
  scripts written against the documented protocol of the forwarding-gate
  release).  The task forbids an ambiguous protocol.
- The native server already supports multiple simultaneous client
  connections with per-connection input/output buffers (`m_clients`); a
  second connection needs no new server infrastructure.
- A single reader per connection guarantees by construction that a command
  response and an event can never be consumed by two readers or
  misassociated.  (Optionally both connection types coexist: the manager
  keeps its command connection for HOLD/RELEASE/STREAM/RESTART and opens a
  second connection only for the subscription.)
- The command path (and its existing tests) remains byte-for-byte
  identical: `STREAM` and `RESTART` keep their exact response contract.

## 2. Wire format

Line-based ASCII, identical framing to the existing protocol (one line per
message, `\n` terminated, case-insensitive commands, trailing whitespace
tolerated).  All messages are human-readable.

### 2.1 Client -> sink

    SUBSCRIBE [V<n>]
    UNSUBSCRIBE
    PING

- `SUBSCRIBE` with no version argument means `V1` (the current and only
  version; convenient for manual use with socat/netcat).
- A subscription belongs to the connection.  Closing the connection
  (either side) removes it; there is no cross-connection subscription
  state.
- `UNSUBSCRIBE` removes the subscription but keeps the connection open.

### 2.2 Sink -> client

Acknowledgements (same grammar as existing commands):

    OK SUBSCRIBED PROTO 1        subscription accepted, protocol version 1
    OK UNSUBSCRIBED              subscription removed
    OK PONG                      unchanged

Events (new line type; the leading `EVENT ` token is the discriminator —
it can never be confused with an `OK `/`ERR ` command response):

    EVENT V1 SEQ <seq> STREAM <state> GEN <gen> DEVICES <k>
    EVENT V1 SEQ <seq> SHUTDOWN

- `<state>` is one of `NONE`, `STOPPED`, `STARTING`, `STREAMING`, `MIXED`
  (the existing `StreamView::State` values; same vocabulary as the `OK
  STREAM` response).
- `<gen>` is the existing stream generation (the same counter the `OK
  STREAM` response reports; increased every time a device completes a
  (re)start; also advanced when a device is removed).  No second,
  independent generation counter is introduced.
- `<k>` is the connected-device count (same value as `OK STREAM`).
- `<seq>` is a per-subscription, monotonically increasing sequence number.
  The snapshot event is seq 1; every subsequent event increments by one.
  There are no gaps.  A new subscription restarts the sequence at 1.

Error responses:

    ERR NO_STREAM_CONTROL        sink built without stream control
    ERR ALREADY_SUBSCRIBED       this connection is already subscribed
    ERR NOT_SUBSCRIBED           UNSUBSCRIBE without a subscription
    ERR UNSUPPORTED_PROTO <v>    client requested a version this sink cannot speak
    ERR UNKNOWN_COMMAND / ERR EMPTY / ERR LINE_TOO_LONG   unchanged

### 2.3 Snapshot (atomic subscribe-and-snapshot)

A successful `SUBSCRIBE` produces, back to back in one write buffer:

    OK SUBSCRIBED PROTO 1
    EVENT V1 SEQ 1 STREAM <state> GEN <gen> DEVICES <k>

The two lines are generated in the same main-loop dispatch in which the
client is registered as a subscriber.  The event stream therefore begins
with the authoritative state at registration time; the client is never
allowed to believe the subscription alone means "ready".

### 2.4 Example event sequence

    C: SUBSCRIBE V1
    S: OK SUBSCRIBED PROTO 1
    S: EVENT V1 SEQ 1 STREAM STARTING GEN 4 DEVICES 2     <- snapshot
    S: EVENT V1 SEQ 2 STREAM STREAMING GEN 5 DEVICES 2    <- restart completed
    S: EVENT V1 SEQ 3 STREAM STOPPED GEN 5 DEVICES 2      <- stream stopped
    C: UNSUBSCRIBE
    S: OK UNSUBSCRIBED

A stale event (e.g. `SEQ 2 STREAM STREAMING GEN 3 ...` with a baseline of
gen 3 or higher captured earlier) is *delivered* but must be **rejected by
the consumer's readiness logic**: readiness demands `STREAMING` **and**
`GEN > baseline`.  Delivery order and dedup make sure a client never
misses a transition; the baseline comparison makes sure a stale one can
never satisfy readiness.

## 3. Race prevention

Control-socket dispatch, D-Bus/GATT callbacks, Device state changes and the
device-set changes all run on the sink's glib main loop thread.  The
`pw::Stream` state-driven start/stop path (`pw/Stream.cxx`: PAUSED and
STREAMING state changes are dispatched on the PipeWire thread loop) reaches
`BufferTimed::StreamStart()/StreamStop()` and then
`Device::StreamStart()/StreamStop()` -- and `Device` **marshals those
requests onto the main loop** before any state changes (`Device.hh`,
"Threading"): a foreign caller only queues a same-priority idle source
carrying a weak reference to the device; the state machine runs exclusively
on the loop thread, requests are FIFO (same-priority sources dispatch in
attachment order), a request for a device destroyed before dispatch is
dropped, and a request for a live device is never lost (it stays attached
until a loop dispatches it).  `Device::NotifyChanged()` therefore fires on
the loop thread only.  The control server additionally does not publish
inline from the notification; it **marshals publication onto the main
loop**:

- A notification that arrives on the main loop thread (D-Bus/GATT
  callbacks, device-set changes, and a `RESTART` dispatched by the control
  socket itself) snapshots the aggregated view at notification time and
  queues it as a publish job.  This is the same view the original inline
  publication read, so ordering and granularity are unchanged.
- A notification that arrives on any other thread (no production path
  today -- Device marshals first; the unit-test fakes exercise it) queues a
  job whose view is derived by `ViewStream()` **on the main loop thread at
  publish time**; the aggregated device set is never read off the main
  loop.
- The publish itself is a one-shot, non-blocking main-loop source
  (`ControlServer::SchedulePublish()`/`OnPublishReady()`); jobs are
  drained in notification order, and the per-connection event sequence,
  identical-view suppression, bounded backlog and slow-client disconnect
  are unchanged.

Marshalling is also what keeps a control-socket `RESTART` alive: the
dispatch holds the server mutex while `Device::Restart()` notifies, so an
inline publish would re-lock the same non-recursive mutex on the same
thread and deadlock the sink's main loop (this deadlock shipped in the
original event-protocol delivery; it is fixed by the deferral above, with
`test_RestartReentry` and the foreign-thread publication test as
regressions).

Consequently, for the subscription contract:

- `SUBSCRIBE` handling registers the subscriber and computes the snapshot
  view **in the same dispatch**; any state change before it is included in
  the snapshot; any state change after it reaches publication through the
  server's own main-loop source and produces a later event (seq > 1).
- A transition that occurs between registration and the snapshot read
  cannot be lost: it is either inside the snapshot or produces a strictly
  later event with a strictly greater seq.
- No timers are involved; events are triggered by the state owners'
  transition notifications (section 5), never by polling.

A successful subscription is *not* readiness: the consumer must evaluate
the snapshot (and every later event) against the recovery baseline.

## 4. Multiple subscribers, slow clients, bounded resources

- Multiple simultaneous subscribed clients are supported (one entry per
  connection, each with its own seq counter and last-published view).
- Event delivery appends the line to the client's existing output buffer
  and flushes non-blocking (`MSG_NOSIGNAL`, `EAGAIN` -> drained by the
  existing `G_IO_OUT` watch).  No blocking socket writes exist on the
  publication path, and no dedicated stream-state lock exists (main-loop
  serialization); a subscriber can never stall a state transition or the
  audio path.
- Backpressure bound: if appending an event would push a subscribed
  client's output buffer past `MAX_EVENT_BACKLOG` bytes (8 KiB, ~180
  events), the server disconnects that subscriber.  A fallen-behind client
  loses its event stream by definition; the only safe recovery is to
  reconnect, resubscribe, and re-evaluate against a fresh snapshot.  The
  disconnect is logged.  The bound keeps memory per subscriber O(8 KiB).
- Client disconnect and server teardown remove the subscription with the
  connection (`CloseClientLocked` / `CleanupLocked`).
- On server shutdown each subscribed client receives a best-effort
  `EVENT ... SHUTDOWN` line before its socket is closed.  EOF remains the
  authoritative shutdown/unavailable signal (a killed process cannot
  deliver events); the Python client treats SHUTDOWN and EOF identically:
  as unavailability, never as readiness.

## 5. Publication points (authoritative transitions only)

Events are published by the state owner, synchronously after the state
actually changes.  There is no synthesizing timer and no repeated
inspection.  `Device` notifies after each real `m_state` /
`m_stream_generation` change; `Asha` notifies after device-set changes;
the publisher in `ControlServer` re-derives the aggregate `StreamView` at
notification time and de-duplicates consecutive identical views.

| Transition                       | Publication point                  |
|----------------------------------|------------------------------------|
| stream init (first side added)   | `Device::AddSide` (UNINITIALIZED -> STOPPED) |
| restart-on-add while STREAMING   | `Device::AddSide` (-> START_STREAMING) |
| start requested (PipeWire, marshalled) | `Device::StreamStartImpl` on the loop thread (-> START_STREAMING) |
| restart initiated                | `Device::Restart` (-> START_STREAMING) |
| restart stop-phase complete      | `Device::OnRestart` (-> START_STREAMING) |
| **ready (readiness point)**      | `Device::Start` (-> STREAMING, generation++) |
| stopped                          | `Device::Stop` (-> STOPPED) |
| PipeWire stream torn down (marshalled) | `Device::StreamStopImpl` on the loop thread (-> UNINITIALIZED) |
| device/side removal              | `Asha::OnRemoveDevice` (generation advanced, possibly NONE) |
| sink shutdown                    | `ControlServer` teardown (best-effort SHUTDOWN event) |

The `STREAMING` notification carries exactly the sink's existing readiness
semantics: every side accepted ASHA Start with an AudioStatus STATUS_OK
acknowledgement (`Device::Start()`).  It does NOT prove audible audio at
the hearing aids.  (Unchanged from the STREAM/RESTART semantics.)

Failed startups are represented by the existing state machine: a failed
Start retries (`OnStarted` failure path) and the state stays
`START_STREAMING` — no invented terminal-failure event exists, matching
the implementation.

## 6. Python consumer (manager side)

`asha_forwarding_control.py` gains `StreamEventSubscriber`: one dedicated
connection, one reader, explicit lifecycle (`subscribe()` returns the
snapshot event, `next_event()`, `close()`), `EVENT` prefix demultiplexing,
strict parsing (malformed -> `ProtocolError`; EOF -> connection error),
request lock around the SUBSCRIBE/UNSUBSCRIBE round trips on its own
connection.  The existing `AshaForwardingController` command client is not
changed on the wire.

The subscriber enforces the sequence contract of section 2.2 on every
event it reads: the first event after `SUBSCRIBE` must be the snapshot
(seq 1) and every later event -- SHUTDOWN included -- must be exactly the
previous number + 1.  A violation (duplicate, decreasing, skipped or
malformed sequence) raises `ProtocolError`, CLOSES the subscription, and
the suspect event is never returned to the consumer, so a broken event
stream can never satisfy a readiness decision.  The tracker is re-armed
by every `subscribe()`: recovery is always a fresh subscription with a
fresh authoritative snapshot, within the caller's remaining deadline.

Read lifetimes are split deliberately: the command handshake (connect,
SUBSCRIBE/UNSUBSCRIBE round trips, the atomic snapshot) is bounded by the
command timeout, while the persistent `next_event()` read has NO
client-side idle timeout -- the sink emits an event only when the stream
view changes, so an unbounded quiet period is a healthy idle
subscription, never evidence of a dead connection (a quiet event stream
must not be confused with a dead connection).  Liveness comes from the
transport (a dead or closed sink surfaces as EOF or connection reset)
and from the caller, which bounds the wait with `READY_TIMEOUT` and
cancels explicitly.  No heartbeat exists in the protocol V1; none is
required for correctness under this liveness model.

`forwarding_gate.py` replaces the polling loop in `wait_stream_ready()`:

1. Run the wait on the coordinator's private asyncio loop as one job:
   subscribe -> snapshot -> await events.
2. Snapshot evaluated against the recovery baseline immediately (covers
   "already ready" and "event between subscribe and Start").
3. Ready = `STREAMING` and `GEN > baseline` (unchanged semantics).
4. Transient disconnect: reconnect (respecting the existing reconnect
   cooldown) while the deadline allows, always with a fresh snapshot;
   never trust state from a dead subscription.
5. Results: `'ready'`, `'timeout'`, `'cancelled'`, `'unavailable'`,
   plus `'unsupported'` (sink has no subscription capability in events
   mode).  Cancellation/shutdown stop immediately and never convert into
   readiness; the gate is never released on any non-ready result.
6. Cancellation bridge: the synchronous caller waits on the job's future
   in bounded slices and re-checks the engine's currency callback between
   slices (the established pattern of the coordinator's threading model);
   the slices perform no sink I/O and drive no readiness decisions —
   readiness comes exclusively from the subscription events.
7. `STREAM`/`RESTART`/HOLD/RELEASE/STATE/PING callers keep their existing
   behavior.

## 7. Configuration and compatibility

- `FORWARDING_HOLD.READY_TIMEOUT` (20 s default) is retained unchanged.
- `FORWARDING_HOLD.READY_POLL_INTERVAL` is retained but deprecated: in
  `events` mode it is ignored; it is used only by the explicit legacy mode.
- New `FORWARDING_HOLD.READY_MODE`:
  - `events` (default): event-driven readiness.  If the connected sink
    does not support SUBSCRIBE (an older sink binary), readiness fails
    explicitly with a diagnostic that names the legacy mode — it never
    silently polls and never falsely reports readiness; the gate stays
    held (safe direction).
  - `poll`: explicitly selected legacy behavior (the previous 250 ms
    `STREAM` polling loop).  Its selection is logged in diagnostics and
    covered by its own tests.
- Older configuration files keep loading (new key optional, default
  `events`); no existing key changes meaning.

## 8. What is intentionally NOT changed

- The forwarding gate, its generation semantics, HOLD/RELEASE acks.
- `Device::SendAudio` and the buffer algorithms' gate wiring. The choke
  point serializes its final generation check and the transport send against
  HOLD/RELEASE (`ForwardingGate::WithOpenGeneration()`), and every buffered
  frame carries the gate generation captured when it entered its buffer or
  queue slot (`BufferTimed`/`BufferNone` frame stamp,
  `BufferThreaded`/`BufferPoll` slot stamp), so a stale frame is rejected
  even across a HOLD->RELEASE cycle between a buffer's early check and the
  send. The per-(re)start generation accounting is unchanged
  (`Device::Start()` bumps `m_stream_generation`;
  `Device::StreamGeneration()`; aggregated, including removed devices, in
  `Asha::ViewStream()`): stale readiness is detected by generation
  comparison.
- The command-connection protocol bytes; `STREAM` stays available for
  diagnostics, initialization and reconciliation (and is still used by
  `resolve_restart_mode()` and the baseline capture at the hold).
- The engine's recovery sequence: baseline -> hold -> Stop -> Start/RESTART
  -> wait readiness -> release only on satisfied conditions.
