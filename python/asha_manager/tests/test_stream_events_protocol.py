#!/usr/bin/env python3
"""Protocol tests for the stream-event subscription client
(process/asha_forwarding_control.py, StreamEventSubscriber) against a fake
sink that speaks the exact SUBSCRIBE/EVENT wire protocol (V1) on a real
AF_UNIX socket.

Covered here: subscription + atomic snapshot, ordered events with per-
subscription sequence numbers, sequence-integrity enforcement (snapshot
seq 1, strictly +1 progression; duplicates, decreases, gaps and malformed
sequence values close the subscription; recovery only through a fresh
subscription and snapshot), the persistent read lifetime (an idle
subscription survives quiet periods longer than the command timeout and
still receives the next event on the ORIGINAL connection), SHUTDOWN
parsing, command/event demultiplexing on the subscription connection
(stale EVENT lines before a command response are discarded, never
misread), malformed lines, protocol version mismatch, missing
stream-control capability, EOF and unavailable sockets.

The recovery-level behavior built on top of this client is covered by
test_forwarding_native_recovery.py; the native server side of the protocol
by the sink's unit tests (test_ControlServer.cxx).
"""
import asyncio
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

from asha_manager.process.asha_forwarding_control import (
    ControlError,
    DEFAULT_TIMEOUT_S,
    ProtocolError,
    StreamControlUnsupportedError,
    StreamEvent,
    StreamEventSubscriber,
    STREAM_EVENT_PROTOCOL,
)


class _FakeEventSink:
    """One-connection-at-a-time asyncio server speaking SUBSCRIBE/EVENT.
    Scriptable: broken lines, wrong protocol versions, missing capability,
    stale events before command responses, server-side close.

    The fake speaks the NATIVE sequence contract (ControlServer.cxx): a
    per-connection counter reset at SUBSCRIBE, the snapshot is seq 1 and
    every event is exactly the previous number + 1.  ``force_seqs`` injects
    anomalies (duplicates, gaps, decreases, malformed values) for one
    event each; ``connections`` counts accepted client connections so
    tests can prove that no reconnection happened."""

    def __init__(self, path):
        self.path = path
        self.stream_state = 'STOPPED'
        self.stream_generation = 4
        self.devices = 1
        self.supports_events = True
        self.proto_reply = STREAM_EVENT_PROTOCOL
        self.send_garbage_on_subscribe = False
        self.stale_event_before_command = False
        self.subscribed = False
        self.event_seq = 0            # per-connection, reset at SUBSCRIBE
        self.connections = 0          # accepted client connections
        self.force_seqs = []          # per-event sequence overrides (anomalies)
        self.received = []
        self.server = None
        self.writer = None
        self.connected = asyncio.Event()

    async def start(self):
        self.server = await asyncio.start_unix_server(self._handle, self.path)
        return self

    async def stop(self):
        # Close the client first so handlers see EOF, then stop listening.
        # (Server.wait_closed() on this CPython does not return promptly
        # even after every handler finished; it is bounded here so a quirk
        # there can never hang a test.)
        await self.close_client()
        if self.server is not None:
            self.server.close()
            try:
                await asyncio.wait_for(self.server.wait_closed(), timeout=0.5)
            except asyncio.TimeoutError:
                pass
            self.server = None

    async def close_client(self):
        writer, self.writer = self.writer, None
        self.subscribed = False
        if writer is not None:
            try:
                writer.close()
                await writer.wait_closed()
            except (OSError, asyncio.TimeoutError):
                pass

    async def _handle(self, reader, writer):
        self.connections += 1
        self.writer = writer
        self.connected.set()
        try:
            while True:
                raw = await reader.readline()
                if not raw:
                    return
                line = raw.decode('ascii', 'replace').strip()
                self.received.append(line)
                if line == 'SUBSCRIBE' or line.startswith('SUBSCRIBE '):
                    if not self.supports_events:
                        await self._send('ERR NO_STREAM_CONTROL')
                        continue
                    if self.subscribed:
                        await self._send('ERR ALREADY_SUBSCRIBED')
                        continue
                    self.subscribed = True
                    if self.send_garbage_on_subscribe:
                        await self._send('WHAT IS THIS')
                        continue
                    self.event_seq = 0     # the native side resets the counter
                    await self._send('OK SUBSCRIBED PROTO %d' % self.proto_reply)
                    await self.publish()          # the atomic snapshot (seq 1)
                elif line == 'UNSUBSCRIBE':
                    if self.stale_event_before_command:
                        await self.publish()      # stale line before the ack
                    self.subscribed = False
                    await self._send('OK UNSUBSCRIBED')
                elif line == 'PING':
                    await self._send('OK PONG')
                else:
                    await self._send('ERR UNKNOWN_COMMAND')
        except (ConnectionResetError, BrokenPipeError):
            pass
        finally:
            # The native server drops per-connection state when the client
            # disconnects: the subscription dies with the connection
            # (ControlServer.cxx CloseClientLocked erases the client).
            if self.writer is writer:
                self.writer = None
                self.subscribed = False

    async def _send(self, text):
        if self.writer is not None:
            self.writer.write((text + '\n').encode('ascii'))
            await self.writer.drain()

    async def publish(self, state=None, generation=None, devices=None, seq=None):
        """Send one event line with the current (or explicit) view to the
        subscribed connection -- never to an unsubscribed one.  The seq
        follows the native per-subscription counter (+1 per event) unless
        overridden (an injected anomaly, or an entry popped from
        ``force_seqs``)."""
        if not self.subscribed or self.writer is None:
            return
        state = self.stream_state if state is None else state
        generation = self.stream_generation if generation is None else generation
        devices = self.devices if devices is None else devices
        if seq is None and self.force_seqs:
            seq = self.force_seqs.pop(0)
        if seq is None:
            self.event_seq += 1
            seq = self.event_seq
        else:
            self.event_seq = seq      # the counter follows what was sent
        await self._send('EVENT V1 SEQ %s STREAM %s GEN %d DEVICES %d'
                         % (seq, state, generation, devices))

    async def publish_shutdown(self, force_seq=None):
        """Send the terminal SHUTDOWN event line (next seq in line, like the
        native side; ``force_seq`` injects an anomaly)."""
        if force_seq is not None:
            seq = force_seq
        elif self.force_seqs:
            seq = self.force_seqs.pop(0)
        else:
            self.event_seq += 1
            seq = self.event_seq
        await self._send('EVENT V1 SEQ %s SHUTDOWN' % seq)


def make_event(state, seq=1, generation=7, devices=1):
    return StreamEvent(proto=STREAM_EVENT_PROTOCOL, seq=seq, state=state,
                       generation=generation, devices=devices)


class TestEventLineParsing(unittest.TestCase):
    def test_stream_event_line_parses(self):
        event = StreamEventSubscriber._parse_event(
            'EVENT V1 SEQ 3 STREAM STREAMING GEN 9 DEVICES 2')
        self.assertEqual((event.proto, event.seq, event.state,
                          event.generation, event.devices),
                         (1, 3, 'STREAMING', 9, 2))
        self.assertTrue(event.ready)
        self.assertFalse(event.shutdown)

    def test_shutdown_event_line_parses(self):
        event = StreamEventSubscriber._parse_event('EVENT V1 SEQ 4 SHUTDOWN')
        self.assertTrue(event.shutdown)
        self.assertIsNone(event.state)
        self.assertFalse(event.ready)

    def test_malformed_lines_raise(self):
        for line in ('OK PONG', 'EVENT V2 SEQ 1 STREAM STOPPED GEN 1 DEVICES 1',
                     'EVENT V1 SEQ X STREAM STOPPED GEN 1 DEVICES 1',
                     'EVENT V1 STREAM STOPPED GEN 1 DEVICES 1',
                     'EVENT V1 SEQ 1 FROB', 'EVENT V1 SEQ 1 STREAM BOGUS GEN 1 DEVICES 1',
                     'EVENT V1 SEQ 1', ''):
            with self.assertRaises(ProtocolError, msg=line):
                StreamEventSubscriber._parse_event(line)

    def test_event_defaults_are_not_ready(self):
        self.assertFalse(make_event('STOPPED').ready)
        self.assertFalse(make_event('STARTING').ready)
        self.assertTrue(make_event('STREAMING').ready)


class TestStreamEventSubscriber(unittest.TestCase):
    """Each test runs its own event loop via asyncio.run -- the
    established pattern of this suite (fresh loop per test, no plugin
    magic), which also keeps the subscriber's private-loop model
    honest."""
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.path = os.path.join(self.tmp.name, 'control.sock')

    def tearDown(self):
        self.tmp.cleanup()

    async def _sink(self, **kwargs):
        sink = _FakeEventSink(self.path)
        for key, value in kwargs.items():
            setattr(sink, key, value)
        await sink.start()
        return sink

    def _subscriber(self):
        return StreamEventSubscriber(self.path, timeout=1.0)

    def test_subscribe_returns_the_atomic_snapshot(self):
        asyncio.run(self._subscribeReturnsTheAtomicSnapshot())

    async def _subscribeReturnsTheAtomicSnapshot(self):
        sink = await self._sink()
        try:
            sub = self._subscriber()
            snapshot = await sub.subscribe()
            self.assertEqual(snapshot.state, 'STOPPED')
            self.assertEqual(snapshot.generation, 4)
            self.assertEqual(snapshot.devices, 1)
            self.assertEqual(snapshot.seq, 1)       # the snapshot is always seq 1
            self.assertEqual(sink.received, ['SUBSCRIBE V1'])
            self.assertEqual(sink.connections, 1)
            await sub.close()
            self.assertFalse(sub.connected)
        finally:
            await sink.stop()

    def test_events_arrive_in_order(self):
        asyncio.run(self._eventsArriveInOrder())

    async def _eventsArriveInOrder(self):
        sink = await self._sink()
        try:
            sub = self._subscriber()
            await sub.subscribe()
            for state, gen in (('STARTING', 5), ('STREAMING', 6), ('STOPPED', 6)):
                sink.stream_state, sink.stream_generation = state, gen
                await sink.publish()
            first = await sub.next_event()
            second = await sub.next_event()
            third = await sub.next_event()
            self.assertEqual([e.state for e in (first, second, third)],
                             ['STARTING', 'STREAMING', 'STOPPED'])
            self.assertEqual([e.generation for e in (first, second, third)],
                             [5, 6, 6])
            # The native sequence contract: strictly +1 from the snapshot.
            self.assertEqual([e.seq for e in (first, second, third)], [2, 3, 4])
            self.assertTrue(second.ready)
            await sub.close()
        finally:
            await sink.stop()

    def test_shutdown_event_is_delivered_as_unavailability(self):
        asyncio.run(self._shutdownEventIsDeliveredAsUnavailability())

    async def _shutdownEventIsDeliveredAsUnavailability(self):
        sink = await self._sink()
        try:
            sub = self._subscriber()
            await sub.subscribe()
            await sink.publish_shutdown()             # the terminal event, seq 2
            event = await sub.next_event()
            self.assertTrue(event.shutdown)
            self.assertFalse(event.ready)
            self.assertEqual(event.seq, 2)            # SHUTDOWN follows the +1 rule
            await sub.close()
        finally:
            await sink.stop()

    def test_unsubscribe_stops_the_event_stream(self):
        asyncio.run(self._unsubscribeStopsTheEventStream())

    async def _unsubscribeStopsTheEventStream(self):
        sink = await self._sink()
        try:
            sub = self._subscriber()
            await sub.subscribe()
            await sub.unsubscribe()
            self.assertIn('UNSUBSCRIBE', sink.received)
            sink.stream_state = 'STREAMING'
            sink.stream_generation = 9
            await sink.publish()
            with self.assertRaises(asyncio.TimeoutError):
                await asyncio.wait_for(sub.next_event(), timeout=0.3)
            await sub.close()
        finally:
            await sink.stop()

    def test_stale_event_before_a_command_response_is_discarded(self):
        asyncio.run(self._staleEventBeforeACommandResponseIsDiscarded())

    async def _staleEventBeforeACommandResponseIsDiscarded(self):
        # The demultiplexing rule: a subscription connection may still hold
        # an in-flight EVENT line from a previous subscription when a command
        # response arrives; the response must be read as the response, and
        # the stale event must not leak into the next subscription.
        sink = await self._sink(stale_event_before_command=True)
        try:
            sub = self._subscriber()
            await sub.subscribe()
            await sub.unsubscribe()                   # ack follows a stale event
            self.assertEqual(sink.received, ['SUBSCRIBE V1', 'UNSUBSCRIBE'])
            # A fresh subscription on the SAME connection still gets a clean
            # snapshot, not the stale line, and the sequence tracker restarts
            # with it (a fresh subscription owns a fresh counter).
            sink.stream_state = 'STREAMING'
            sink.stream_generation = 12
            snapshot = await sub.subscribe()
            self.assertEqual((snapshot.state, snapshot.generation), ('STREAMING', 12))
            self.assertEqual(snapshot.seq, 1)
            await sub.close()
        finally:
            await sink.stop()

    def test_malformed_subscribe_answer_raises_protocol_error(self):
        asyncio.run(self._malformedSubscribeAnswerRaisesProtocolError())

    async def _malformedSubscribeAnswerRaisesProtocolError(self):
        sink = await self._sink(send_garbage_on_subscribe=True)
        try:
            sub = self._subscriber()
            with self.assertRaises(ProtocolError):
                await sub.subscribe()
            self.assertFalse(sub.connected)           # dropped, not half-open
        finally:
            await sink.stop()

    def test_protocol_version_mismatch_raises(self):
        asyncio.run(self._protocolVersionMismatchRaises())

    async def _protocolVersionMismatchRaises(self):
        sink = await self._sink(proto_reply=STREAM_EVENT_PROTOCOL + 1)
        try:
            sub = self._subscriber()
            with self.assertRaises(ProtocolError):
                await sub.subscribe()
            self.assertFalse(sub.connected)
        finally:
            await sink.stop()

    def test_sink_without_events_raises_unsupported(self):
        asyncio.run(self._sinkWithoutEventsRaisesUnsupported())

    async def _sinkWithoutEventsRaisesUnsupported(self):
        sink = await self._sink(supports_events=False)
        try:
            sub = self._subscriber()
            with self.assertRaises(StreamControlUnsupportedError):
                await sub.subscribe()
            self.assertFalse(sub.connected)
            # The command interface of the sink is untouched by the refusal.
            self.assertEqual(sink.received, ['SUBSCRIBE V1'])
        finally:
            await sink.stop()

    def test_eof_raises_control_error(self):
        asyncio.run(self._eofRaisesControlError())

    async def _eofRaisesControlError(self):
        sink = await self._sink()
        try:
            sub = self._subscriber()
            await sub.subscribe()
            await sink.close_client()                 # sink drops the client
            with self.assertRaises(ControlError):
                await sub.next_event()
            self.assertFalse(sub.connected)
        finally:
            await sink.stop()

    def test_unavailable_socket_raises_control_unavailable(self):
        asyncio.run(self._unavailableSocketRaisesControlUnavailable())

    async def _unavailableSocketRaisesControlUnavailable(self):
        sub = self._subscriber()                      # nothing is listening
        with self.assertRaises(ControlError):
            await sub.subscribe()
        self.assertFalse(sub.connected)

    def test_close_is_idempotent(self):
        asyncio.run(self._closeIsIdempotent())

    async def _closeIsIdempotent(self):
        sink = await self._sink()
        try:
            sub = self._subscriber()
            await sub.subscribe()
            await sub.close()
            await sub.close()
            self.assertFalse(sub.connected)
        finally:
            await sink.stop()

    def test_next_event_without_subscription_raises(self):
        asyncio.run(self._nextEventWithoutSubscriptionRaises())

    async def _nextEventWithoutSubscriptionRaises(self):
        sink = await self._sink()
        try:
            sub = self._subscriber()
            with self.assertRaises(ControlError):
                await sub.next_event()
        finally:
            await sink.stop()

    def test_idle_subscription_survives_beyond_command_timeout(self):
        # Finding-1 regression: a persistent event read has NO client-side
        # idle timeout.  The subscription stays silent -- the stream state
        # does not change -- for longer than the command timeout
        # (DEFAULT_TIMEOUT_S); that silence is a healthy idle subscription,
        # not a dead connection.  The ORIGINAL connection must still be the
        # one in use afterwards (no reconnect, no resubscribe) and must
        # receive a qualifying event published after the quiet period.
        #
        # The idle wait below is the CONTRACT BOUNDARY itself
        # (DEFAULT_TIMEOUT_S + margin), not an arbitrary sleep; everything
        # else is synchronized on the parked read task and the fake sink's
        # events.
        asyncio.run(self._idleSubscriptionSurvivesBeyondCommandTimeout())

    async def _idleSubscriptionSurvivesBeyondCommandTimeout(self):
        sink = await self._sink()
        try:
            # Default timeout == DEFAULT_TIMEOUT_S: the exact value whose
            # abuse caused the defect (a 5 s event read timeout).
            sub = StreamEventSubscriber(self.path)
            snapshot = await sub.subscribe()
            self.assertEqual((snapshot.seq, snapshot.state, snapshot.generation),
                             (1, 'STOPPED', 4))
            baseline = snapshot.generation

            # Park the persistent read; it must span the whole idle window.
            reader = asyncio.ensure_future(sub.next_event())
            await asyncio.sleep(DEFAULT_TIMEOUT_S + 0.5)

            # 2./3. Quiet for longer than DEFAULT_TIMEOUT_S: the read is
            # still parked, the subscription is still the ORIGINAL
            # connection, and the sink saw exactly one connection and one
            # SUBSCRIBE (a reconnect would have to resubscribe).
            self.assertFalse(
                reader.done(),
                'the event read must survive quiet periods longer than '
                'the command timeout')
            self.assertTrue(sub.connected)
            self.assertEqual(sink.connections, 1)
            self.assertEqual(sink.received, ['SUBSCRIBE V1'])

            # 4. A qualifying transition: STREAMING at a generation newer
            # than the pre-idle baseline.
            sink.stream_state = 'STREAMING'
            sink.stream_generation = baseline + 1
            await sink.publish()                      # seq 2

            # 5. The ORIGINAL subscription receives it; readiness succeeds.
            event = await asyncio.wait_for(reader, timeout=2.0)
            self.assertTrue(event.ready)
            self.assertEqual((event.seq, event.state, event.generation),
                             (2, 'STREAMING', baseline + 1))
            self.assertEqual(sink.connections, 1)     # still no reconnect
            await sub.close()
        finally:
            await sink.stop()


class TestSequenceIntegrity(unittest.TestCase):
    """Sequence-integrity enforcement (the native contract: snapshot seq 1,
    every event exactly the previous number + 1, no gaps, no duplicates).
    A violation closes the subscription, the suspect event is never
    returned, and recovery happens only through a fresh subscription with
    a fresh authoritative snapshot."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.path = os.path.join(self.tmp.name, 'control.sock')

    def tearDown(self):
        self.tmp.cleanup()

    async def _sink(self, **kwargs):
        sink = _FakeEventSink(self.path)
        for key, value in kwargs.items():
            setattr(sink, key, value)
        await sink.start()
        return sink

    def _subscriber(self):
        return StreamEventSubscriber(self.path, timeout=1.0)

    def test_valid_progression_is_delivered_in_full(self):
        asyncio.run(self._validProgressionIsDeliveredInFull())

    async def _validProgressionIsDeliveredInFull(self):
        sink = await self._sink()
        try:
            sub = self._subscriber()
            snapshot = await sub.subscribe()
            events = [snapshot]
            for state, gen in (('STARTING', 5), ('STREAMING', 6), ('MIXED', 6)):
                sink.stream_state, sink.stream_generation = state, gen
                await sink.publish()
                events.append(await sub.next_event())
            self.assertEqual([e.seq for e in events], [1, 2, 3, 4])
            self.assertEqual([e.state for e in events],
                             ['STOPPED', 'STARTING', 'STREAMING', 'MIXED'])
            self.assertTrue(events[2].ready)
            await sub.close()
        finally:
            await sink.stop()

    async def _subscribeToViolation(self, sink):
        """Subscribe, take one valid event (seq 2), then let the CALLER's
        injected anomaly ride the next publish.  Returns (sub, sink)."""
        sub = self._subscriber()
        snapshot = await sub.subscribe()
        self.assertEqual(snapshot.seq, 1)
        sink.stream_state, sink.stream_generation = 'STARTING', 5
        await sink.publish()                          # valid seq 2
        second = await sub.next_event()
        self.assertEqual(second.seq, 2)
        return sub

    def test_a_duplicate_sequence_closes_the_subscription(self):
        asyncio.run(self._aDuplicateSequenceClosesTheSubscription())

    async def _aDuplicateSequenceClosesTheSubscription(self):
        sink = await self._sink()
        try:
            sub = await self._subscribeToViolation(sink)
            # The SAME seq again, carrying a view that would otherwise be
            # the readiness answer: it must never be returned.
            sink.stream_state, sink.stream_generation = 'STREAMING', 99
            await sink.publish(seq=2)
            with self.assertRaises(ProtocolError):
                await sub.next_event()
            self.assertFalse(sub.connected)           # closed, not half-open
        finally:
            await sink.stop()

    def test_a_decreasing_sequence_closes_the_subscription(self):
        asyncio.run(self._aDecreasingSequenceClosesTheSubscription())

    async def _aDecreasingSequenceClosesTheSubscription(self):
        sink = await self._sink()
        try:
            sub = await self._subscribeToViolation(sink)
            sink.stream_state, sink.stream_generation = 'STREAMING', 99
            await sink.publish(seq=1)                 # backwards
            with self.assertRaises(ProtocolError):
                await sub.next_event()
            self.assertFalse(sub.connected)
        finally:
            await sink.stop()

    def test_a_sequence_gap_closes_the_subscription(self):
        asyncio.run(self._aSequenceGapClosesTheSubscription())

    async def _aSequenceGapClosesTheSubscription(self):
        sink = await self._sink()
        try:
            sub = await self._subscribeToViolation(sink)
            sink.stream_state, sink.stream_generation = 'STREAMING', 99
            await sink.publish(seq=9)                 # skipped 3..8
            with self.assertRaises(ProtocolError):
                await sub.next_event()
            self.assertFalse(sub.connected)
        finally:
            await sink.stop()

    def test_a_malformed_sequence_closes_the_subscription(self):
        asyncio.run(self._aMalformedSequenceClosesTheSubscription())

    async def _aMalformedSequenceClosesTheSubscription(self):
        sink = await self._sink()
        try:
            sub = await self._subscribeToViolation(sink)
            sink.stream_state, sink.stream_generation = 'STREAMING', 99
            await sink.publish(seq='X')               # not a number
            with self.assertRaises(ProtocolError):
                await sub.next_event()
            self.assertFalse(sub.connected)
        finally:
            await sink.stop()

    def test_a_non_one_snapshot_sequence_is_rejected(self):
        asyncio.run(self._aNonOneSnapshotSequenceIsRejected())

    async def _aNonOneSnapshotSequenceIsRejected(self):
        # The native side always produces the snapshot as seq 1; anything
        # else is a broken subscription and is rejected before the snapshot
        # can ever be mistaken for authoritative state.
        sink = await self._sink(force_seqs=[7])
        try:
            sub = self._subscriber()
            with self.assertRaises(ProtocolError):
                await sub.subscribe()
            self.assertFalse(sub.connected)
        finally:
            await sink.stop()

    def test_shutdown_sequence_is_validated(self):
        asyncio.run(self._shutdownSequenceIsValidated())

    async def _shutdownSequenceIsValidated(self):
        # SHUTDOWN follows the same +1 rule; a SHUTDOWN that skips numbers
        # is a protocol violation, never a licence to treat the connection
        # as authoritative.
        sink = await self._sink()
        try:
            sub = self._subscriber()
            await sub.subscribe()                     # snapshot seq 1
            await sink.publish_shutdown(force_seq=5)  # skipped 2..4
            with self.assertRaises(ProtocolError):
                await sub.next_event()
            self.assertFalse(sub.connected)
        finally:
            await sink.stop()

    def test_recovery_after_a_violation_needs_a_fresh_subscription(self):
        asyncio.run(self._recoveryAfterAViolationNeedsAFreshSubscription())

    async def _recoveryAfterAViolationNeedsAFreshSubscription(self):
        # After a sequence violation the old subscription is dead; recovery
        # is a NEW subscription on a NEW connection whose fresh snapshot
        # re-arms the tracker at seq 1 -- events of the broken subscription
        # can never leak into it.
        sink = await self._sink()
        try:
            sub = await self._subscribeToViolation(sink)
            await sink.publish(seq=9)                 # the violation
            with self.assertRaises(ProtocolError):
                await sub.next_event()
            self.assertFalse(sub.connected)
            first_connections = sink.connections

            # The reconnect (what _ready_events_job does): a fresh
            # subscriber whose fresh snapshot re-arms the tracker at seq 1
            # and reports the sink's CURRENT authoritative state -- not the
            # broken subscription's last view.
            sink.stream_state, sink.stream_generation = 'STARTING', 5
            fresh = self._subscriber()
            snapshot = await fresh.subscribe()
            self.assertEqual((snapshot.seq, snapshot.state, snapshot.generation),
                             (1, 'STARTING', 5))
            self.assertEqual(sink.connections, first_connections + 1)
            sink.stream_state, sink.stream_generation = 'STREAMING', 6
            await sink.publish()
            event = await fresh.next_event()
            self.assertEqual((event.seq, event.state, event.generation),
                             (2, 'STREAMING', 6))
            self.assertTrue(event.ready)
            await fresh.close()
        finally:
            await sink.stop()


if __name__ == '__main__':
    unittest.main(verbosity=2)
