"""Asyncio controller for the asha_pipewire_sink audio forwarding gate.

Vendored copy of asha_pipewire_sink ``python/asha_forwarding_control.py``
(protocol version as of the forwarding-gate feature; the sink's copy is the
source of truth for the wire protocol).  It is reused verbatim -- not
reimplemented -- so the manager and the sink agree on HOLD / RELEASE / STATE /
PING semantics and the OK/ERR acknowledgement grammar.  The control socket
itself is owned by the sink process; this module never creates a second one.


This module is the Python side of the local control socket exposed by
`asha_pipewire_sink` (see docs/forwarding_gate.md in that repository). It
lets a controller hold or release audio forwarding at runtime while the
virtual PipeWire sink stays active, e.g. to coordinate forwarding with an
ASHA stream recovery performed through the project's own Start/Stop
mechanisms.

Example:
    import asyncio
    from asha_forwarding_control import AshaForwardingController

    async def main():
        controller = AshaForwardingController.default_path()
        await controller.connect()
        await controller.hold_forwarding(True)     # audio stops reaching ASHA
        # ... perform stream recovery with the existing ASHA controls ...
        await controller.hold_forwarding(False)    # fresh audio resumes
        state = await controller.query_state()
        await controller.close()

The controller never talks to the ASHA protocol itself. Besides the
forwarding gate it can ask the sink for the ASHA stream state (``query_stream``)
and for an idempotent restart of the stream through the sink's own lifecycle
(``restart_stream``); the sink performs the ASHA Stop/Start, this module only
sends the request.

Only the Python standard library is used.
"""

from __future__ import annotations

import asyncio
import os
from dataclasses import dataclass

__all__ = [
    "AshaForwardingController",
    "StreamEventSubscriber",
    "ControlError",
    "ControlUnavailableError",
    "ProtocolError",
    "StreamControlUnsupportedError",
    "GateState",
    "StreamState",
    "StreamEvent",
    "RestartOutcome",
]

DEFAULT_TIMEOUT_S = 5.0

# Wire protocol version of the SUBSCRIBE/EVENT extension (the sink answers
# "OK SUBSCRIBED PROTO <n>" and tags every event "EVENT V<n> ...").
STREAM_EVENT_PROTOCOL = 1


class ControlError(Exception):
    """A control request failed (rejected by the sink, timed out, or the
    connection broke while the request was pending)."""


class ControlUnavailableError(ControlError):
    """The control socket could not be used at all: the sink is not running,
    the path does not exist, or permission was denied."""


class ProtocolError(ControlError):
    """The sink answered with something this client does not understand.
    Usually a version mismatch between controller and sink."""


class StreamControlUnsupportedError(ControlError):
    """The sink does not implement the STREAM / RESTART commands (a sink that
    only has the forwarding gate, or a server built without stream control)."""


@dataclass(frozen=True)
class GateState:
    """A snapshot of the native forwarding gate."""

    held: bool
    generation: int

    def __str__(self) -> str:  # pragma: no cover - convenience only
        return f"{'HELD' if self.held else 'OPEN'} gen {self.generation}"


STREAM_STATES = frozenset({"NONE", "STOPPED", "STARTING", "STREAMING", "MIXED"})
RESTART_RESULTS = frozenset({"ACCEPTED", "ALREADY", "NONE"})


@dataclass(frozen=True)
class StreamState:
    """A snapshot of the native ASHA stream lifecycle.

    ``state`` is NONE, STOPPED, STARTING, STREAMING or MIXED. ``generation``
    increases every time a device completes a (re)start, so a value greater
    than one read earlier proves a NEW stream session became ready after that
    point. ``ready`` (state STREAMING) is the sink's own acknowledgement that
    every side accepted ASHA Start with a status OK; it does not prove that
    audio is audible.
    """

    state: str
    generation: int
    devices: int

    @property
    def ready(self) -> bool:
        return self.state == "STREAMING"

    def __str__(self) -> str:  # pragma: no cover - convenience only
        return f"{self.state} gen {self.generation} devices {self.devices}"


@dataclass(frozen=True)
class RestartOutcome:
    """The sink's answer to RESTART. ACCEPTED: a stop/start sequence began.
    ALREADY: one was already in progress and nothing was done. NONE: no
    device is connected. ``generation`` is the stream generation when the
    sink answered; readiness is a later ``query_stream`` with state
    STREAMING and a larger generation."""

    result: str
    generation: int

    @property
    def accepted(self) -> bool:
        return self.result == "ACCEPTED"


@dataclass(frozen=True)
class StreamEvent:
    """One stream-state notification (or the initial snapshot) of the
    SUBSCRIBE/EVENT protocol.

    ``state``/``generation``/``devices`` mirror the one-shot ``STREAM``
    response; ``generation`` is the SAME stream counter (no second counter
    exists). ``seq`` is the per-subscription sequence number (the snapshot
    is seq 1, no gaps). ``state is None`` marks the terminal SHUTDOWN
    event: the sink is going away and the connection will close; it is
    unavailability, never readiness.

    A ``ready`` event (state STREAMING) still carries the sink's own
    readiness semantics -- every ASHA Start was acknowledged -- it does NOT
    prove audible audio. Readiness against a recovery baseline additionally
    demands ``generation > baseline``; a STALE event (older generation) is
    never sufficient.
    """

    proto: int
    seq: int
    state: str | None
    generation: int | None
    devices: int | None

    @property
    def shutdown(self) -> bool:
        return self.state is None

    @property
    def ready(self) -> bool:
        return self.state == "STREAMING"

    def __str__(self) -> str:  # pragma: no cover - convenience only
        if self.shutdown:
            return f"EVENT V{self.proto} SEQ {self.seq} SHUTDOWN"
        return (f"EVENT V{self.proto} SEQ {self.seq} STREAM {self.state}"
                f" GEN {self.generation} DEVICES {self.devices}")


class AshaForwardingController:
    """Client for the asha_pipewire_sink forwarding-gate control socket.

    One instance manages one connection. Requests are acknowledged by the
    native side, so a successful call means the gate state really changed
    (or was already in the requested state). All requests are idempotent.
    """

    def __init__(self, socket_path: str, *, timeout: float = DEFAULT_TIMEOUT_S):
        if not socket_path:
            raise ValueError("socket_path must be a non-empty string")
        self._path = socket_path
        self._timeout = float(timeout)
        self._reader: asyncio.StreamReader | None = None
        self._writer: asyncio.StreamWriter | None = None
        self._request_lock = asyncio.Lock()

    @classmethod
    def default_path(cls, *, timeout: float = DEFAULT_TIMEOUT_S) -> "AshaForwardingController":
        """Controller for the sink's default socket location
        ($XDG_RUNTIME_DIR/asha_pipewire_sink/control.sock)."""
        xdg = os.environ.get("XDG_RUNTIME_DIR")
        if not xdg:
            raise ControlUnavailableError(
                "XDG_RUNTIME_DIR is not set and no explicit socket path was given"
            )
        return cls(os.path.join(xdg, "asha_pipewire_sink", "control.sock"), timeout=timeout)

    @property
    def socket_path(self) -> str:
        return self._path

    @property
    def timeout(self) -> float:
        return self._timeout

    @property
    def connected(self) -> bool:
        return self._writer is not None and not self._writer.is_closing()

    async def connect(self) -> None:
        """Connect to the control socket. Raises ControlUnavailableError if
        the sink is unreachable (not running, stale path, permissions)."""
        async with self._request_lock:
            await self._connect_locked()

    async def close(self) -> None:
        """Close the connection. Safe to call repeatedly."""
        async with self._request_lock:
            await self._close_locked()

    async def hold_forwarding(self, held: bool) -> GateState:
        """Hold (True) or release (False) audio forwarding.

        Returns the post-request native gate state, including the gate
        generation, so the caller can verify what the sink actually did.

        - Holding stops audio from reaching the ASHA devices while the
          PipeWire sink keeps running and the media player keeps playing.
          Audio that arrives while held is discarded by the sink.
        - Releasing resumes forwarding with fresh audio only; audio captured
          before or during the hold is never replayed.
        - This never sends ASHA Start/Stop commands and never touches the
          PipeWire stream or the Bluetooth connection.

        Idempotent: holding an already-held gate (or releasing an open one)
        succeeds and reports the unchanged generation.
        """
        return await self._request("HOLD" if held else "RELEASE")

    async def query_state(self) -> GateState:
        """Query the native gate state (strongest available confirmation that
        the sink is holding or forwarding audio)."""
        return await self._request("STATE")

    async def query_stream(self) -> StreamState:
        """Query the ASHA stream lifecycle state and generation (a pure
        query: it never changes anything). Raises StreamControlUnsupportedError
        when the sink does not implement stream control."""
        result = await self._request("STREAM")
        assert isinstance(result, StreamState)
        return result

    async def restart_stream(self) -> RestartOutcome:
        """Ask the sink to restart the ASHA stream through its own lifecycle
        (ACP Stop on every side, then ACP Start with the status
        acknowledgement awaited). Idempotent: a restart already in flight is
        reported as ALREADY and never produces a second ACP Start. This only
        INITIATES the sequence; poll ``query_stream`` for readiness. It does
        not touch the PipeWire stream, the forwarding gate or the Bluetooth
        connection. Raises StreamControlUnsupportedError on sinks without
        stream control."""
        result = await self._request("RESTART")
        assert isinstance(result, RestartOutcome)
        return result

    async def ping(self) -> None:
        """Check that the control interface answers. Raises ControlError on
        timeout or connection failure."""
        await self._request("PING")

    # ------------------------------------------------------------------ #
    # internals                                                          #
    # ------------------------------------------------------------------ #

    async def _connect_locked(self) -> None:
        if self.connected:
            return
        try:
            self._reader, self._writer = await asyncio.wait_for(
                asyncio.open_unix_connection(self._path), timeout=self._timeout
            )
        except (FileNotFoundError, ConnectionRefusedError, PermissionError, IsADirectoryError) as e:
            raise ControlUnavailableError(
                f"control socket {self._path} unavailable: {e}"
            ) from e
        except asyncio.TimeoutError as e:
            raise ControlError(f"connect to {self._path} timed out") from e
        except OSError as e:
            raise ControlUnavailableError(
                f"control socket {self._path} unavailable: {e}"
            ) from e

    async def _close_locked(self) -> None:
        writer, self._writer = self._writer, None
        self._reader = None
        if writer is not None:
            try:
                writer.close()
                await asyncio.wait_for(writer.wait_closed(), timeout=self._timeout)
            except (OSError, asyncio.TimeoutError):
                pass  # Best effort; the socket is being discarded anyway.

    async def _request(self, command: str) -> "GateState | StreamState | RestartOutcome | None":
        """Send one request line and read one response line."""
        async with self._request_lock:
            if not self.connected:
                await self._connect_locked()
            writer, reader = self._writer, self._reader
            assert writer is not None and reader is not None

            try:
                writer.write(command.encode("ascii") + b"\n")
                await asyncio.wait_for(writer.drain(), timeout=self._timeout)
                line = await asyncio.wait_for(reader.readline(), timeout=self._timeout)
            except asyncio.TimeoutError as e:
                # A request that times out leaves the connection in an
                # unknown state (a response may still arrive later); drop
                # the connection so the next request starts clean.
                await self._close_locked()
                raise ControlError(f"'{command}' timed out after {self._timeout}s") from e
            except (ConnectionResetError, BrokenPipeError) as e:
                await self._close_locked()
                raise ControlError(
                    f"native process dropped the connection during '{command}': {e}"
                ) from e
            except OSError as e:
                await self._close_locked()
                raise ControlError(f"I/O error during '{command}': {e}") from e

            if not line:
                # EOF: the native process exited (or closed the socket).
                await self._close_locked()
                raise ControlError(
                    f"native process closed the control socket during '{command}'"
                )

            return self._parse_response(command, line.decode("ascii", "replace"))

    @staticmethod
    def _parse_response(command: str, line: str) -> "GateState | StreamState | RestartOutcome | None":
        resp = line.strip()
        if resp.startswith("ERR "):
            if command in ("STREAM", "RESTART") and (
                    resp.upper().startswith("ERR UNKNOWN") or resp == "ERR NO_STREAM_CONTROL"):
                raise StreamControlUnsupportedError(f"sink does not support '{command}': {resp}")
            raise ControlError(f"sink rejected '{command}': {resp}")
        if command == "STREAM":
            parts = resp.split()
            # OK STREAM <state> GEN <n> DEVICES <k>
            if (len(parts) == 7 and parts[:2] == ["OK", "STREAM"] and parts[3] == "GEN"
                    and parts[5] == "DEVICES" and parts[2] in STREAM_STATES):
                try:
                    return StreamState(state=parts[2], generation=int(parts[4]), devices=int(parts[6]))
                except ValueError:
                    pass
            raise ProtocolError(f"unrecognized response to {command}: {resp!r}")
        if command == "RESTART":
            parts = resp.split()
            # OK RESTART <result> GEN <n>
            if (len(parts) == 5 and parts[:2] == ["OK", "RESTART"] and parts[3] == "GEN"
                    and parts[2] in RESTART_RESULTS):
                try:
                    return RestartOutcome(result=parts[2], generation=int(parts[4]))
                except ValueError:
                    pass
            raise ProtocolError(f"unrecognized response to {command}: {resp!r}")
        if resp == "OK PONG":
            return None
        if resp.startswith("OK HELD GEN ") or resp.startswith("OK OPEN GEN "):
            held = resp.startswith("OK HELD")
            try:
                gen = int(resp.rsplit(" ", 1)[1])
            except ValueError as exc:
                raise ProtocolError(f"malformed generation in response to {command}: {resp!r}") from exc
            return GateState(held=held, generation=gen)
        raise ProtocolError(f"unrecognized response to {command}: {resp!r}")


class StreamEventSubscriber:
    """Persistent stream-state event subscription over the sink's control
    socket (the SUBSCRIBE/EVENT extension, protocol V1).

    The subscription lives on its OWN connection to the control socket, so
    the command grammar of :class:`AshaForwardingController` (strictly one
    request -> one response line) is untouched and an asynchronous EVENT
    line can never be mistaken for a command response: on this connection
    the client only ever sends SUBSCRIBE / UNSUBSCRIBE / PING, and every
    line the sink sends after the acknowledgement starts with "EVENT ".
    One reader consumes the connection -- there are never two readers on
    one socket.

    Lifecycle (explicit, no implicit reconnection):
      * ``subscribe()`` connects, sends ``SUBSCRIBE V1`` and returns the
        initial snapshot as a :class:`StreamEvent` (the sink produces the
        subscription and the snapshot atomically, so no transition can be
        lost in between; the snapshot is NOT readiness by itself).
      * ``next_event()`` returns the next :class:`StreamEvent` and raises
        ControlError on EOF/connection loss (the caller decides the
        reconnect policy -- fresh connection, fresh snapshot).
      * ``unsubscribe()`` removes the subscription, keeping the connection.
      * ``close()`` closes the connection (which also removes the
        subscription on the sink side). Idempotent.

    Read lifetimes are deliberately split:
      * The command handshake (connect, SUBSCRIBE/UNSUBSCRIBE round trips
        and the atomic snapshot that follows the ack) is bounded by the
        command timeout -- the snapshot is produced in the same dispatch as
        the ack, so a snapshot that does not arrive is a broken sink.
      * The persistent event read (``next_event()``) has NO client-side
        idle timeout.  The sink emits an event only when the stream view
        actually changes, so an unbounded quiet period is a healthy idle
        subscription, never evidence of a dead connection.  Liveness comes
        from the transport (a dead or closed sink surfaces as EOF or
        connection reset) and from the caller, which bounds the wait with
        its own deadline (the recovery wait applies READY_TIMEOUT itself)
        and cancels explicitly.

    Sequence integrity (the native contract, ControlServer.cxx): the
    per-subscription counter starts at the snapshot (seq 1) and every
    subsequent event -- SHUTDOWN included -- is exactly the previous
    number + 1; identical views are never re-emitted, so there are no
    duplicates and no gaps.  Every event read is validated against this
    contract; a violation raises ProtocolError and CLOSES the connection,
    and the suspect event is never returned (so it can never satisfy a
    readiness decision).  Recovery is a fresh subscription with a fresh
    authoritative snapshot, within the caller's remaining deadline.  The
    tracker is per subscription: each ``subscribe()`` re-arms it at the
    new snapshot, so events of different connections or previous
    subscriptions can never be confused.

    A StreamControlUnsupportedError from ``subscribe()`` means this sink
    does not implement the event protocol (an older sink binary): callers
    must fail explicitly, never silently fall back to polling.
    """

    def __init__(self, socket_path: str, *, timeout: float = DEFAULT_TIMEOUT_S):
        if not socket_path:
            raise ValueError("socket_path must be a non-empty string")
        self._path = socket_path
        self._timeout = float(timeout)
        self._reader: asyncio.StreamReader | None = None
        self._writer: asyncio.StreamWriter | None = None
        # Sequence tracker of the CURRENT subscription: None until a
        # validated snapshot arms it, then the last accepted seq.  Reset by
        # each subscribe() -- a fresh subscription owns a fresh counter.
        self._last_seq: int | None = None
        # Serializes the SUBSCRIBE/UNSUBSCRIBE round trips on this
        # connection; the event reads are serialized by the single
        # consumer pattern of next_event() (one waiter at a time).
        self._request_lock = asyncio.Lock()

    @property
    def socket_path(self) -> str:
        return self._path

    @property
    def connected(self) -> bool:
        return self._writer is not None and not self._writer.is_closing()

    async def subscribe(self) -> StreamEvent:
        """Connect (if needed) and subscribe. Returns the initial snapshot.

        Raises ControlUnavailableError when the socket cannot be used at
        all, StreamControlUnsupportedError when the sink has no event
        protocol, ProtocolError on a malformed/mismatched answer and
        ControlError on timeouts or a connection lost mid-handshake."""
        async with self._request_lock:
            if not self.connected:
                await self._connect_locked()
            writer, reader = self._writer, self._reader
            assert writer is not None and reader is not None
            line = await self._exchange_locked("SUBSCRIBE V%d" % STREAM_EVENT_PROTOCOL)
            resp = line.strip()
            if resp == "ERR NO_STREAM_CONTROL":
                await self._close_locked()
                raise StreamControlUnsupportedError(
                    f"sink does not support the stream event protocol: {resp}")
            parts = resp.split()
            # OK SUBSCRIBED PROTO <n>
            if not (len(parts) == 4 and parts[:2] == ["OK", "SUBSCRIBED"]
                    and parts[2] == "PROTO"):
                await self._close_locked()
                raise ProtocolError(f"unrecognized answer to SUBSCRIBE: {resp!r}")
            try:
                proto = int(parts[3])
            except ValueError as exc:
                await self._close_locked()
                raise ProtocolError(f"unrecognized SUBSCRIBE protocol: {resp!r}") from exc
            if proto != STREAM_EVENT_PROTOCOL:
                await self._close_locked()
                raise ProtocolError(
                    f"sink speaks event protocol V{proto}, this client speaks "
                    f"V{STREAM_EVENT_PROTOCOL}")
            # A fresh subscription restarts the per-subscription sequence
            # (the native side resets its counter at SUBSCRIBE and the
            # snapshot is always seq 1).  Disarm here so the snapshot is
            # validated as the FIRST event of THIS subscription, never
            # against a previous connection's counter.
            self._last_seq = None
            # The snapshot follows the acknowledgement atomically (the sink
            # produces both in one dispatch).  It is therefore the tail of
            # the command handshake and keeps the command timeout; the
            # unbounded quiet-lifetime rules start with next_event().
            return await self._read_event_locked(timeout=self._timeout)

    async def next_event(self) -> StreamEvent:
        """The next stream-state event.

        The read has NO client-side idle timeout: a subscription that stays
        silent is a healthy idle subscription, not a dead connection (the
        sink emits an event only when the stream view actually changes).
        Liveness is bounded by the transport -- a dead or closed sink
        surfaces as EOF or connection reset -- and by the CALLER, which
        applies its own deadline (the recovery wait wraps this call in
        asyncio.wait_for with the remaining READY_TIMEOUT) and cancels
        explicitly.  Raises ControlError on EOF/connection loss and
        ProtocolError on a malformed line or a sequence-integrity
        violation; in both cases the subscription is closed and recovery
        is a fresh subscribe with a fresh snapshot."""
        async with self._request_lock:
            if not self.connected:
                raise ControlError("event subscription is not connected")
            return await self._read_event_locked(timeout=None)

    async def unsubscribe(self) -> None:
        """Remove the subscription; the connection stays open. Idempotent
        for an already-unsubscribed or closed connection (a closed
        connection removed its subscription by definition)."""
        async with self._request_lock:
            if not self.connected:
                return
            line = await self._exchange_locked("UNSUBSCRIBE")
            resp = line.strip()
            if resp == "OK UNSUBSCRIBED" or resp == "ERR NOT_SUBSCRIBED":
                return
            await self._close_locked()
            raise ProtocolError(f"unrecognized answer to UNSUBSCRIBE: {resp!r}")

    async def close(self) -> None:
        """Close the connection. Safe to call repeatedly."""
        async with self._request_lock:
            await self._close_locked()

    # ------------------------------------------------------------------ #
    # internals                                                          #
    # ------------------------------------------------------------------ #

    async def _connect_locked(self) -> None:
        try:
            self._reader, self._writer = await asyncio.wait_for(
                asyncio.open_unix_connection(self._path), timeout=self._timeout
            )
        except (FileNotFoundError, ConnectionRefusedError, PermissionError, IsADirectoryError) as e:
            raise ControlUnavailableError(
                f"control socket {self._path} unavailable: {e}"
            ) from e
        except asyncio.TimeoutError as e:
            raise ControlError(f"connect to {self._path} timed out") from e
        except OSError as e:
            raise ControlUnavailableError(
                f"control socket {self._path} unavailable: {e}"
            ) from e

    async def _close_locked(self) -> None:
        writer, self._writer = self._writer, None
        self._reader = None
        if writer is not None:
            try:
                writer.close()
                await asyncio.wait_for(writer.wait_closed(), timeout=self._timeout)
            except (OSError, asyncio.TimeoutError):
                pass  # Best effort; the socket is being discarded anyway.

    async def _exchange_locked(self, command: str) -> str:
        """One request line -> one response line (SUBSCRIBE/UNSUBSCRIBE).

        EVENT lines read here are stale leftovers of a PREVIOUS subscription
        on this connection (e.g. published between an UNSUBSCRIBE and a new
        SUBSCRIBE); they carry no current-subscription meaning and are
        discarded, so a command response can never be misread and a fresh
        subscription always starts from its own atomic snapshot."""
        writer, reader = self._writer, self._reader
        assert writer is not None and reader is not None
        try:
            writer.write(command.encode("ascii") + b"\n")
            await asyncio.wait_for(writer.drain(), timeout=self._timeout)
            while True:
                line = await asyncio.wait_for(reader.readline(), timeout=self._timeout)
                if not line:
                    await self._close_locked()
                    raise ControlError(
                        f"native process closed the control socket during '{command}'")
                text = line.decode("ascii", "replace")
                if text.startswith("EVENT "):
                    continue
                return text
        except asyncio.TimeoutError as e:
            await self._close_locked()
            raise ControlError(f"'{command}' timed out after {self._timeout}s") from e
        except (ConnectionResetError, BrokenPipeError) as e:
            await self._close_locked()
            raise ControlError(
                f"native process dropped the connection during '{command}': {e}") from e
        except OSError as e:
            await self._close_locked()
            raise ControlError(f"I/O error during '{command}': {e}") from e

    async def _read_event_locked(self, timeout: float | None) -> StreamEvent:
        """Read one EVENT line (or fail).  Strict: anything that is not a
        well-formed EVENT line is a protocol error, never silently ignored,
        and any protocol violation -- a malformed line or a sequence
        regression -- CLOSES the connection, because an event stream whose
        integrity is broken can never be trusted for readiness again.

        ``timeout`` bounds the read like a command round trip when given
        (the atomic snapshot of the subscribe handshake); ``None`` waits
        indefinitely -- the persistent event-read lifetime, where silence
        is a healthy idle subscription."""
        reader = self._reader
        assert reader is not None
        try:
            if timeout is None:
                line = await reader.readline()
            else:
                line = await asyncio.wait_for(reader.readline(), timeout=timeout)
        except asyncio.TimeoutError as e:
            await self._close_locked()
            raise ControlError(
                f"stream event read timed out after {timeout}s") from e
        except (ConnectionResetError, BrokenPipeError) as e:
            await self._close_locked()
            raise ControlError(
                f"native process dropped the event connection: {e}") from e
        except OSError as e:
            await self._close_locked()
            raise ControlError(f"I/O error while reading stream events: {e}") from e
        if not line:
            await self._close_locked()
            raise ControlError("native process closed the event connection")
        try:
            event = self._parse_event(line.decode("ascii", "replace"))
        except ProtocolError:
            await self._close_locked()
            raise
        # Sequence integrity (the native contract, ControlServer.cxx): the
        # snapshot is seq 1 and every event -- SHUTDOWN included -- is
        # exactly the previous number + 1 (identical views are never
        # re-emitted, so there are no duplicates and no gaps).  A violation
        # closes the subscription and the event is never returned, so it
        # can never reach (let alone satisfy) a readiness decision.
        expected = 1 if self._last_seq is None else self._last_seq + 1
        if event.seq != expected:
            await self._close_locked()
            raise ProtocolError(
                f"stream event sequence violation: expected SEQ {expected}, "
                f"got SEQ {event.seq} ({event}); the subscription is closed, "
                f"recovery requires a fresh subscription and snapshot")
        self._last_seq = event.seq
        return event

    @staticmethod
    def _parse_event(line: str) -> StreamEvent:
        """EVENT V1 SEQ <n> STREAM <state> GEN <g> DEVICES <k>
           EVENT V1 SEQ <n> SHUTDOWN"""
        resp = line.strip()
        parts = resp.split()
        if not (len(parts) >= 5 and parts[0] == "EVENT"
                and parts[1].upper().startswith("V")
                and parts[2] == "SEQ"):
            raise ProtocolError(f"unrecognized event line: {resp!r}")
        try:
            proto = int(parts[1][1:])
            seq = int(parts[3])
        except ValueError as exc:
            raise ProtocolError(f"malformed event line: {resp!r}") from exc
        if proto != STREAM_EVENT_PROTOCOL:
            raise ProtocolError(
                f"event speaks protocol V{proto}, this client speaks "
                f"V{STREAM_EVENT_PROTOCOL}: {resp!r}")
        if len(parts) == 5 and parts[4] == "SHUTDOWN":
            return StreamEvent(proto=proto, seq=seq, state=None,
                               generation=None, devices=None)
        if (len(parts) == 10 and parts[4] == "STREAM" and parts[6] == "GEN"
                and parts[8] == "DEVICES" and parts[5] in STREAM_STATES):
            try:
                return StreamEvent(proto=proto, seq=seq, state=parts[5],
                                   generation=int(parts[7]), devices=int(parts[9]))
            except ValueError:
                pass
        raise ProtocolError(f"malformed event line: {resp!r}")
