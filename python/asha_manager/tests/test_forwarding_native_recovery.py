#!/usr/bin/env python3
"""Tests for the native stream-recovery half of FORWARDING_HOLD.

Two layers, both deterministic (events, barriers, controlled parking -- never a
sleep as the synchronization mechanism):

* Engine level (``TestNativeEngine*``): the ASHA stream-control engine driven
  with a scripted native gate.  Pinned: the sink's OWN restart replaces the
  GATT Start (no duplicate Start), readiness is the sink's acknowledgement and
  never a completed write, failed / timed-out / unavailable / superseded
  recoveries leave the gate held, an obsolete recovery can never open the gate
  for a newer close, and the engine never fabricates a PipeWire transition.
* Coordinator level (``TestCoordinatorNative*``): the real coordinator against
  a fake sink speaking the real STREAM/RESTART protocol over a real AF_UNIX
  socket.  Pinned: hold/release are serialized and token-guarded, the readiness
  wait demands STREAMING with a generation newer than the baseline, capability
  is re-probed after a sink restart, and shutdown never opens a gate for a
  stream that is not confirmed ready.

Outside these tests' claims: the sink process itself (see the native unit
tests), real PipeWire, BlueZ and hearing aids.
"""
import os
import socketserver
import sys
import tempfile
import threading
import time
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from asha_manager.config.settings import ForwardingHoldSettings
from asha_manager.process.asha_forwarding_control import RestartOutcome
from asha_manager.process.forwarding_gate import ForwardingGateCoordinator
from test_forwarding_hold_integration import (
    MAC1, MAC2, START_HEX, STOP_HEX, FakeBackend, FakeGate, _Logger, make_engine, quiesce,
)

WAIT = 5.0


class EventTimeline(list):
    """A shared timeline whose ``wait_until`` blocks on a condition, so tests
    wait for an operation to HAPPEN instead of sleeping."""

    def __init__(self):
        super().__init__()
        self._cond = threading.Condition()

    def append(self, item):
        with self._cond:
            super().append(item)
            self._cond.notify_all()

    def wait_until(self, predicate, timeout=WAIT):
        with self._cond:
            return self._cond.wait_for(lambda: predicate(list(self)), timeout)


def ops(timeline):
    return [item[0] for item in timeline]


class FakeNativeGate(FakeGate):
    """FakeGate + the native stream-control surface of the coordinator."""

    def __init__(self, timeline, **kwargs):
        settings = kwargs.pop('settings', None) or ForwardingHoldSettings(
            enabled=True, restart_via='native')
        super().__init__(timeline, settings=settings, **kwargs)
        self.mode = 'native'                # what resolve_restart_mode() answers
        self.stream_generation = 1
        self.restart_result = 'ACCEPTED'    # 'ACCEPTED' | 'ALREADY' | 'NONE' | None (unacknowledged)
        self.restart_calls = 0
        self.baseline_marks = 0
        self._baseline = None
        # Readiness wait: parks until the test sets ready_event, then returns
        # ready_result.  ``waiting`` signals that the engine is inside the wait.
        self.waiting = threading.Event()
        self.ready_event = threading.Event()
        self.ready_result = 'ready'
        # Optional scripted outcomes, consumed one per readiness wait before
        # falling back to ready_result.  Lets a test express "the first wait
        # times out, later ones succeed" without racing a mid-test flip of
        # ready_result against an engine that retries immediately.
        self.ready_script = []
        self.before_ready_return = None     # callable run just before 'ready' is returned

    def resolve_restart_mode(self):
        return self.mode

    def hold(self, reason='stop-dispatch'):
        ok = super().hold(reason)
        if ok:
            self._baseline = self.stream_generation
        return ok

    def stream_baseline(self):
        return self._baseline

    def mark_stream_baseline(self):
        self.baseline_marks += 1
        self._baseline = self.stream_generation
        return self._baseline

    def restart_stream(self):
        self.restart_calls += 1
        self._timeline.append(('gate-restart',))
        if self.restart_result is None:
            return None
        return RestartOutcome(result=self.restart_result, generation=self.stream_generation)

    def wait_stream_ready(self, baseline, cancelled=None, timeout=None):
        self._timeline.append(('gate-wait', baseline))
        self.waiting.set()
        while True:
            if cancelled is not None and cancelled():
                return 'cancelled'
            if self.ready_event.wait(0.005):
                break
        result = self.ready_script.pop(0) if self.ready_script else self.ready_result
        if result == 'ready' and self.before_ready_return is not None:
            self.before_ready_return()
        return result


def make_native_engine(gate_settings=None, **engine_kwargs):
    timeline = EventTimeline()
    gate = FakeNativeGate(timeline, settings=gate_settings)
    backend = FakeBackend(timeline)
    engine, backend, dm, logger = make_engine(backend=backend, gate=gate, **engine_kwargs)
    engine.on_reader_session_started()
    engine.on_stream_state('STREAMING')     # the startup baseline: dispatches nothing
    quiesce(engine)
    return engine, gate, backend, dm, logger, timeline


def messages(engine):
    return [e.message or '' for e in engine.published]


class TestNativeEngineRecovery(unittest.TestCase):
    def setUp(self):
        (self.engine, self.gate, self.backend, self.dm,
         self.logger, self.timeline) = make_native_engine()

    def tearDown(self):
        self.gate.ready_event.set()
        self.engine.shutdown()

    def test_native_recovery_order_and_no_gatt_start(self):
        self.gate.ready_event.set()
        self.assertTrue(self.engine.request_stream_recovery(source='test'))
        quiesce(self.engine)
        # hold -> existing ASHA_CONTROL stop path -> the sink's own restart ->
        # readiness wait -> release.  The Start is the sink's, never written
        # from here (no duplicate ASHA Start).
        self.assertEqual(ops(self.timeline), ['gate-hold', 'write', 'write',
                                              'gate-restart', 'gate-wait', 'gate-release'])
        written = [w[2] for w in self.backend.writes]
        self.assertEqual(written, [STOP_HEX, STOP_HEX])
        self.assertEqual(self.gate.held_by_us(), False)
        self.assertEqual(self.gate.restart_calls, 1)

    def test_readiness_wait_uses_the_baseline_taken_at_the_hold(self):
        self.gate.stream_generation = 7
        self.gate.ready_event.set()
        self.engine.request_stream_recovery(source='test')
        quiesce(self.engine)
        waits = [item for item in self.timeline if item[0] == 'gate-wait']
        self.assertEqual(waits, [('gate-wait', 7)])

    def test_forwarding_stays_held_while_the_stream_is_not_ready(self):
        self.assertTrue(self.engine.request_stream_recovery(source='test'))
        self.assertTrue(self.gate.waiting.wait(WAIT))
        # Stop written, restart accepted, still waiting: held, nothing released,
        # and the successful GATT writes alone released nothing.
        self.assertEqual(self.gate.held_by_us(), True)
        self.assertNotIn('gate-release', ops(self.timeline))
        self.gate.ready_event.set()
        quiesce(self.engine)
        self.assertEqual(ops(self.timeline)[-1], 'gate-release')

    def test_no_pipewire_transition_is_fabricated(self):
        calls = []
        original = self.engine.on_stream_state
        self.engine.on_stream_state = lambda *a, **k: (calls.append(a), original(*a, **k))[1]
        self.gate.ready_event.set()
        self.engine.request_stream_recovery(source='test')
        quiesce(self.engine)
        self.assertEqual(calls, [], 'recovery must not report PAUSED/STREAMING itself')
        self.assertEqual(self.engine._observed, 'STREAMING')     # the sink never left STREAMING

    def test_restart_not_acknowledged_keeps_the_gate_held(self):
        self.gate.restart_result = None
        self.engine.request_stream_recovery(source='test')
        quiesce(self.engine)
        self.assertNotIn('gate-wait', ops(self.timeline))
        self.assertNotIn('gate-release', ops(self.timeline))
        self.assertEqual(self.gate.held_by_us(), True)
        self.assertTrue(any('not acknowledged' in m for m in messages(self.engine)))

    def test_sink_without_a_device_keeps_the_gate_held(self):
        self.gate.restart_result = 'NONE'
        self.engine.request_stream_recovery(source='test')
        quiesce(self.engine)
        self.assertNotIn('gate-release', ops(self.timeline))
        self.assertEqual(self.gate.held_by_us(), True)

    def test_timeout_does_not_release(self):
        self.gate.ready_result = 'timeout'
        self.gate.ready_event.set()
        self.engine.request_stream_recovery(source='test')
        quiesce(self.engine)
        self.assertNotIn('gate-release', ops(self.timeline))
        self.assertEqual(self.gate.held_by_us(), True)
        self.assertTrue(any('in time' in m for m in messages(self.engine)))

    def test_unreachable_sink_while_waiting_does_not_release(self):
        self.gate.ready_result = 'unavailable'
        self.gate.ready_event.set()
        self.engine.request_stream_recovery(source='test')
        quiesce(self.engine)
        self.assertNotIn('gate-release', ops(self.timeline))
        self.assertEqual(self.gate.held_by_us(), True)

    def test_new_pause_during_the_wait_cancels_it_without_release(self):
        self.engine.request_stream_recovery(source='test')
        self.assertTrue(self.gate.waiting.wait(WAIT))
        self.engine.on_stream_state('PAUSED')          # a newer close supersedes the recovery
        quiesce(self.engine)
        self.assertNotIn('gate-release', ops(self.timeline))
        self.assertEqual(self.gate.held_by_us(), True)

    def test_ready_but_superseded_before_release_never_opens_the_gate(self):
        # The TOCTOU window: the wait already answered 'ready', and a newer close
        # arrives before the release is sent.  The guard, evaluated inside the
        # release, must refuse; the old recovery cannot open the gate.
        self.gate.before_ready_return = lambda: self.engine.on_stream_state('PAUSED')
        self.gate.ready_event.set()
        self.engine.request_stream_recovery(source='test')
        quiesce(self.engine)
        self.assertNotIn('gate-release', ops(self.timeline))
        self.assertEqual(self.gate.held_by_us(), True)
        self.assertFalse(any('forwarding released' in m for m in messages(self.engine)))

    def test_duplicate_recovery_requests_issue_one_restart(self):
        self.assertTrue(self.engine.request_stream_recovery(source='first'))
        self.assertTrue(self.gate.waiting.wait(WAIT))
        self.assertTrue(self.engine.request_stream_recovery(source='second'))   # deduplicated
        self.assertTrue(self.engine.request_stream_recovery(source='third'))
        self.gate.ready_event.set()
        quiesce(self.engine)
        self.assertEqual(self.gate.restart_calls, 1)
        self.assertEqual(ops(self.timeline).count('gate-hold'), 1)
        self.assertEqual(len(self.backend.writes_for(MAC1, STOP_HEX)), 1)

    def test_disconnect_then_reconnect_keeps_gate_state_correct(self):
        self.gate.ready_result = 'timeout'            # the sink lost its device: never ready
        self.gate.ready_event.set()
        self.dm.set([])
        self.engine.request_stream_recovery(source='test')
        quiesce(self.engine)
        self.assertNotIn('gate-release', ops(self.timeline))
        # No connected device: the recovery refuses to run; the gate is untouched
        # (never held by this attempt, never released).
        self.assertEqual(self.gate.restart_calls, 0)
        self.assertNotIn('gate-hold', ops(self.timeline))
        # Reconnect: a later recovery succeeds and releases exactly once.
        self.dm.set([(MAC1, 'Left', 'primary'), (MAC2, 'Right', 'secondary')])
        self.gate.ready_result = 'ready'
        self.engine.request_stream_recovery(source='again')
        quiesce(self.engine)
        self.assertEqual(ops(self.timeline).count('gate-release'), 1)
        self.assertEqual(self.gate.held_by_us(), False)

    def test_a_held_gate_from_a_failed_attempt_is_released_by_the_next_success(self):
        self.gate.ready_result = 'timeout'
        self.gate.ready_event.set()
        self.engine.request_stream_recovery(source='first')
        quiesce(self.engine)
        self.assertEqual(self.gate.held_by_us(), True)
        marks = self.gate.baseline_marks
        self.gate.ready_result = 'ready'
        self.gate.stream_generation = 4
        self.engine.request_stream_recovery(source='second')
        quiesce(self.engine)
        # No second hold (already held), but a FRESH baseline for this attempt.
        self.assertEqual(ops(self.timeline).count('gate-hold'), 1)
        self.assertEqual(self.gate.baseline_marks, marks + 1)
        self.assertEqual(ops(self.timeline).count('gate-release'), 1)

    def test_shutdown_while_waiting_for_readiness_does_not_deadlock(self):
        self.engine.request_stream_recovery(source='test')
        self.assertTrue(self.gate.waiting.wait(WAIT))
        done = threading.Event()
        threading.Thread(target=lambda: (self.engine.shutdown(), done.set()), daemon=True).start()
        self.assertTrue(done.wait(WAIT), 'shutdown must cancel the readiness wait')
        self.assertNotIn('gate-release', ops(self.timeline))
        self.assertEqual(self.gate.shutdown_calls, 1)


class TestNativeEngineAllStops(unittest.TestCase):
    """ENGAGE=all-stops: the pause-driven cycle with the native restart."""

    def setUp(self):
        settings = ForwardingHoldSettings(enabled=True, restart_via='native', engage='all-stops')
        (self.engine, self.gate, self.backend, self.dm,
         self.logger, self.timeline) = make_native_engine(gate_settings=settings)

    def tearDown(self):
        self.gate.ready_event.set()
        self.engine.shutdown()

    def test_pause_holds_before_stop_and_resume_restarts_natively_then_releases(self):
        self.engine.on_stream_state('PAUSED')
        quiesce(self.engine)
        self.assertEqual(ops(self.timeline), ['gate-hold', 'write', 'write'])
        self.assertEqual([w[2] for w in self.backend.writes], [STOP_HEX, STOP_HEX])
        self.assertEqual(self.gate.held_by_us(), True)         # stopped: still held
        self.gate.ready_event.set()
        self.engine.on_stream_state('STREAMING')               # the real resume
        quiesce(self.engine)
        self.assertEqual(ops(self.timeline)[3:], ['gate-restart', 'gate-wait', 'gate-release'])
        # The Start is the sink's: not one GATT Start was written.
        self.assertEqual(self.backend.writes_for(MAC1, START_HEX), [])
        self.assertEqual(self.backend.writes_for(MAC2, START_HEX), [])
        self.assertEqual(self.gate.held_by_us(), False)

    def test_repeated_streaming_reports_do_not_duplicate_the_restart(self):
        self.engine.on_stream_state('PAUSED')
        quiesce(self.engine)
        self.engine.on_stream_state('STREAMING')
        self.assertTrue(self.gate.waiting.wait(WAIT))
        self.engine.on_stream_state('STREAMING')               # duplicate report while restarting
        self.gate.ready_event.set()
        quiesce(self.engine)
        self.assertEqual(self.gate.restart_calls, 1)

    def test_resume_without_readiness_leaves_the_gate_held(self):
        self.engine.on_stream_state('PAUSED')
        quiesce(self.engine)
        self.gate.ready_result = 'timeout'
        self.gate.ready_event.set()
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        self.assertNotIn('gate-release', ops(self.timeline))
        self.assertEqual(self.gate.held_by_us(), True)

    def test_pause_during_the_restart_supersedes_it_without_release(self):
        self.engine.on_stream_state('PAUSED')
        quiesce(self.engine)
        self.engine.on_stream_state('STREAMING')
        self.assertTrue(self.gate.waiting.wait(WAIT))
        self.engine.on_stream_state('PAUSED')
        quiesce(self.engine)
        self.assertNotIn('gate-release', ops(self.timeline))
        self.assertEqual(self.gate.held_by_us(), True)


class TestNativeEngineHoldFailurePolicy(unittest.TestCase):
    def test_native_required_but_unsupported_aborts_the_recovery(self):
        engine, gate, backend, _dm, _log, timeline = make_native_engine()
        try:
            gate.mode = None                 # RESTART_VIA=native on a gate-only sink
            engine.request_stream_recovery(source='test')
            quiesce(engine)
            self.assertEqual(ops(timeline), [])           # no hold, no stop, nothing written
            self.assertEqual(backend.writes, [])
        finally:
            engine.shutdown()

    def test_native_required_but_unsupported_aborts_an_observed_stop_under_all_stops(self):
        settings = ForwardingHoldSettings(enabled=True, restart_via='native', engage='all-stops')
        engine, gate, backend, _dm, _log, timeline = make_native_engine(gate_settings=settings)
        try:
            gate.mode = None
            engine.on_stream_state('PAUSED')
            quiesce(engine)
            self.assertEqual(backend.writes, [])
        finally:
            engine.shutdown()

    def test_proceed_policy_falls_back_to_the_gatt_start_without_the_gate(self):
        settings = ForwardingHoldSettings(enabled=True, restart_via='native',
                                          on_hold_failure='proceed')
        engine, gate, backend, _dm, _log, timeline = make_native_engine(gate_settings=settings)
        try:
            gate.mode = None
            engine.request_stream_recovery(source='test')
            quiesce(engine)
            self.assertEqual([w[2] for w in backend.writes],
                             [STOP_HEX, STOP_HEX, START_HEX, START_HEX])
            self.assertNotIn('gate-release', ops(timeline))
            self.assertNotIn('gate-restart', ops(timeline))
        finally:
            engine.shutdown()


class TestAutoRecover(unittest.TestCase):
    """FORWARDING_HOLD.AUTO_RECOVER: the stream left closed while PipeWire is
    still STREAMING (no transition will ever come) recovers by itself, bounded."""

    def _engine(self, **gate_kwargs):
        defaults = dict(enabled=True, restart_via='native', auto_recover=True,
                        auto_recover_delay=0.0, auto_recover_max_attempts=2)
        defaults.update(gate_kwargs)
        return make_native_engine(gate_settings=ForwardingHoldSettings(**defaults))

    def test_disabled_by_default_schedules_nothing(self):
        engine, gate, backend, _dm, _log, timeline = make_native_engine()
        try:
            gate.ready_result = 'timeout'
            gate.ready_event.set()
            engine.request_stream_recovery(source='test')
            quiesce(engine)
            self.assertIsNone(engine._auto_timer)
            self.assertEqual(engine._auto_attempts, 0)
        finally:
            engine.shutdown()

    def test_failed_recovery_retries_automatically_and_stops_at_the_bound(self):
        engine, gate, backend, _dm, logger, timeline = self._engine()
        try:
            gate.ready_result = 'timeout'
            gate.ready_event.set()
            engine.request_stream_recovery(source='manual')     # attempt 0: fails
            # Two automatic attempts follow (the bound), each a full recovery.
            self.assertTrue(timeline.wait_until(lambda t: ops(t).count('gate-restart') == 3))
            quiesce(engine)
            self.assertEqual(gate.restart_calls, 3)
            self.assertEqual(engine._auto_attempts, 2)
            self.assertTrue(any('exhausted' in msg for _lvl, msg in logger.records))
            # Never released: every attempt failed.
            self.assertNotIn('gate-release', ops(timeline))
            self.assertEqual(gate.held_by_us(), True)
        finally:
            engine.shutdown()

    def test_a_successful_automatic_attempt_releases_and_ends_the_episode(self):
        engine, gate, backend, _dm, _log, timeline = self._engine()
        try:
            gate.ready_script = ['timeout']           # the manual attempt fails, the automatic one succeeds
            gate.ready_event.set()
            engine.request_stream_recovery(source='manual')
            self.assertTrue(timeline.wait_until(lambda t: 'gate-release' in ops(t)))
            self.assertGreaterEqual(ops(timeline).count('gate-restart'), 2)
            quiesce(engine)
            self.assertEqual(gate.held_by_us(), False)
            self.assertEqual(engine._auto_attempts, 0)
        finally:
            engine.shutdown()

    def test_a_real_transition_supersedes_the_pending_automatic_recovery(self):
        engine, gate, backend, _dm, _log, timeline = self._engine(auto_recover_delay=3600.0)
        try:
            gate.ready_result = 'timeout'
            gate.ready_event.set()
            engine.request_stream_recovery(source='manual')
            quiesce(engine)
            self.assertIsNotNone(engine._auto_timer)            # scheduled, an hour away
            engine.on_stream_state('PAUSED')                    # the player paused
            self.assertIsNone(engine._auto_timer)
            self.assertEqual(engine._auto_attempts, 0)
        finally:
            engine.shutdown()

    def test_shutdown_cancels_the_pending_automatic_recovery(self):
        engine, gate, backend, _dm, _log, timeline = self._engine(auto_recover_delay=3600.0)
        gate.ready_result = 'timeout'
        gate.ready_event.set()
        engine.request_stream_recovery(source='manual')
        quiesce(engine)
        self.assertIsNotNone(engine._auto_timer)
        engine.shutdown()
        self.assertIsNone(engine._auto_timer)

    def test_an_unconfirmed_gatt_start_while_streaming_triggers_a_recovery(self):
        # The ordinary STREAMING -> Start dispatch ends unconfirmed while the
        # observed state stays STREAMING: nothing would ever re-trigger it.
        engine, gate, backend, _dm, _log, timeline = self._engine(restart_via='gatt')
        try:
            backend.fail_macs = {MAC1}
            self.assertTrue(engine.request_start(source='test'))
            self.assertTrue(timeline.wait_until(lambda t: 'gate-hold' in ops(t)))
            quiesce(engine)
            # The automatic recovery ran its hold and stop path.
            self.assertGreaterEqual(len(backend.writes_for(MAC2, STOP_HEX)), 1)
        finally:
            engine.shutdown()


# ======================================================================
# Coordinator level: the real coordinator against a fake native sink.
# ======================================================================
class _NativeSinkHandler(socketserver.StreamRequestHandler):
    def handle(self):
        sink = self.server.sink
        with sink.lock:
            sink.connections.append(self.connection)
        for raw in self.rfile:
            line = raw.decode('ascii', 'replace').strip()
            with sink.lock:
                sink.received.append(line)
                if line == 'HOLD':
                    sink.gate_generation += 1
                    sink.held = True
                elif line == 'RELEASE':
                    sink.gate_generation += 1
                    sink.held = False
                elif line == 'STREAM':
                    sink.stream_queries += 1
                    sink.stream_query_event.set()
                elif line == 'SUBSCRIBE' or line.startswith('SUBSCRIBE '):
                    sink.handle_subscribe(self.connection, line)
                elif line == 'UNSUBSCRIBE':
                    sink.handle_unsubscribe(self.connection)
                responses = self._responses(sink, line)
            for response in responses:
                sink.send_line(self.connection, response)
            if line == 'RELEASE' and sink.release_blocker is not None:
                sink.release_started.set()
                sink.release_blocker.wait(WAIT)

    @staticmethod
    def _responses(sink, line):
        gate = 'HELD' if sink.held else 'OPEN'
        if line in ('HOLD', 'RELEASE', 'STATE'):
            return ['OK %s GEN %d' % (gate, sink.gate_generation)]
        if line == 'PING':
            return ['OK PONG']
        if line == 'STREAM' and sink.supports_stream:
            return ['OK STREAM %s GEN %d DEVICES 1'
                    % (sink.stream_state, sink.stream_generation)]
        if line == 'RESTART' and sink.supports_stream:
            sink.stream_state = 'STARTING'
            return ['OK RESTART ACCEPTED GEN %d' % sink.stream_generation]
        if line == 'SUBSCRIBE' or line.startswith('SUBSCRIBE '):
            return []          # answered by handle_subscribe (ack + snapshot)
        if line == 'UNSUBSCRIBE':
            return []          # answered by handle_unsubscribe
        return ['ERR UNKNOWN_COMMAND']


class _UnixServer(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
    daemon_threads = True


class NativeFakeSink:
    """A fake sink speaking the real wire protocol of the control socket:
    HOLD/RELEASE/STATE/PING/STREAM/RESTART plus the SUBSCRIBE/EVENT stream
    extension (protocol V1), so the coordinator's REAL event client is
    exercised end to end over a real AF_UNIX socket."""

    def __init__(self, path, supports_stream=True, supports_events=True):
        self.path = path
        self.supports_stream = supports_stream
        self.supports_events = supports_events
        self.lock = threading.Lock()
        self.received = []
        self.held = False
        self.gate_generation = 0
        self.stream_state = 'STREAMING'
        self.stream_generation = 1
        self.stream_queries = 0
        self.stream_query_event = threading.Event()
        self.release_blocker = None
        self.release_started = threading.Event()
        self.connections = []
        # Event subscriptions: connection -> per-connection event sequence.
        self.subscribers = {}
        self.server = None
        self.thread = None

    # -- lifecycle -------------------------------------------------------
    def start(self):
        self.server = _UnixServer(self.path, _NativeSinkHandler)
        self.server.sink = self
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def stop(self):
        if self.server is not None:
            self.server.shutdown()
            self.server.server_close()
            self.thread.join(WAIT)
            self.server = None
            # A sink process that dies takes its live connections with it.
            with self.lock:
                connections, self.connections = self.connections, []
                self.subscribers = {}
            for conn in connections:
                try:
                    conn.shutdown(2)   # socket.SHUT_RDWR
                    conn.close()
                except OSError:
                    pass
            try:
                os.unlink(self.path)
            except OSError:
                pass

    # -- wire helpers -----------------------------------------------------
    def send_line(self, conn, text):
        """One wire line to one connection; safe from the test thread."""
        try:
            conn.sendall((text + '\n').encode('ascii'))
        except OSError:
            pass

    def handle_subscribe(self, conn, line):
        """SUBSCRIBE [V1]: ack + the atomic snapshot (one dispatch)."""
        if not self.supports_events:
            self.send_line(conn, 'ERR NO_STREAM_CONTROL')
            return
        if conn in self.subscribers:
            self.send_line(conn, 'ERR ALREADY_SUBSCRIBED')
            return
        self.subscribers[conn] = 0
        self.send_line(conn, 'OK SUBSCRIBED PROTO 1')
        self.publish_event(conn=conn)

    def handle_unsubscribe(self, conn):
        if conn not in self.subscribers:
            self.send_line(conn, 'ERR NOT_SUBSCRIBED')
            return
        del self.subscribers[conn]
        self.send_line(conn, 'OK UNSUBSCRIBED')

    def publish_event(self, state=None, generation=None, conn=None):
        """Deliver the current view as an event to one or every subscriber.
        Called from the test thread (the stand-in for the native state
        owner's authoritative transition points); identical consecutive
        views are not filtered here -- the TEST decides what transitions
        happen, and real transitions always change the view."""
        state = self.stream_state if state is None else state
        generation = self.stream_generation if generation is None else generation
        targets = [conn] if conn is not None else list(self.subscribers)
        for target in targets:
            if target not in self.subscribers:
                continue
            self.subscribers[target] += 1
            seq = self.subscribers[target]
            self.send_line(target, 'EVENT V1 SEQ %d STREAM %s GEN %d DEVICES 1'
                           % (seq, state, generation))

    def subscriber_count(self):
        with self.lock:
            return len(self.subscribers)

    # -- scripted transitions ---------------------------------------------
    def complete_restart(self):
        """The restart finished: the readiness point (STREAMING, new gen)."""
        with self.lock:
            self.stream_generation += 1
            self.stream_state = 'STREAMING'
        self.publish_event()

    def fail_restart(self):
        """The restart did NOT complete: still starting, same generation."""
        with self.lock:
            self.stream_state = 'STARTING'
        self.publish_event()

    def wire_gate_commands(self):
        with self.lock:
            return [c for c in self.received if c in ('HOLD', 'RELEASE')]


def make_coordinator(path, **over):
    kwargs = dict(enabled=True, socket_path=path, request_timeout=1.0, reconnect_cooldown=0.0,
                  worker_join_timeout=2.0, restart_via='auto', ready_timeout=0.6,
                  ready_poll_interval=0.05)
    kwargs.update(over)
    logger = _Logger()
    return ForwardingGateCoordinator(ForwardingHoldSettings(**kwargs), logger), logger


class TestCoordinatorNative(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.path = os.path.join(self.tmp.name, 'control.sock')
        self.sink = NativeFakeSink(self.path)
        self.sink.start()
        self.coordinator, self.logger = make_coordinator(self.path)

    def tearDown(self):
        self.coordinator.shutdown()
        self.sink.stop()
        self.tmp.cleanup()

    def test_hold_records_the_stream_generation_as_the_baseline(self):
        self.sink.stream_generation = 5
        self.assertTrue(self.coordinator.hold('test'))
        self.assertEqual(self.coordinator.stream_baseline(), 5)
        self.assertEqual(self.coordinator.hold_token(), 1)

    def test_a_stale_streaming_state_is_never_ready(self):
        self.coordinator.hold('test')
        baseline = self.coordinator.stream_baseline()
        # The sink still says STREAMING at the SAME generation: a stale stream
        # from before the close.  Not ready, whatever the state string says.
        self.assertEqual(self.coordinator.wait_stream_ready(baseline, timeout=0.3), 'timeout')

    def test_ready_needs_streaming_and_a_newer_generation(self):
        self.coordinator.hold('test')
        baseline = self.coordinator.stream_baseline()
        self.assertTrue(self.coordinator.restart_stream().accepted)
        result = []
        waiter = threading.Thread(target=lambda: result.append(
            self.coordinator.wait_stream_ready(baseline, timeout=WAIT)))
        waiter.start()
        # The wait subscribes on its event connection and evaluates the
        # atomic snapshot; readiness arrives as the sink's own EVENT.
        self.assertTrue(self._wait_for_subscriber())
        # An event that does not carry a NEWER generation (the restart still
        # in flight) never satisfies readiness.
        self.sink.fail_restart()
        self.sink.complete_restart()
        waiter.join(WAIT)
        self.assertEqual(result, ['ready'])

    def test_readiness_wait_never_polls_the_stream(self):
        self.coordinator.hold('test')
        baseline = self.coordinator.stream_baseline()
        self.assertTrue(self.coordinator.restart_stream().accepted)
        queries_before = self.sink.stream_queries
        result = []
        waiter = threading.Thread(target=lambda: result.append(
            self.coordinator.wait_stream_ready(baseline, timeout=WAIT)))
        waiter.start()
        self.assertTrue(self._wait_for_subscriber())
        self.sink.complete_restart()
        waiter.join(WAIT)
        self.assertEqual(result, ['ready'])
        # Not a single STREAM query was spent on readiness detection.
        self.assertEqual(self.sink.stream_queries, queries_before)

    def test_ready_before_the_wait_is_in_the_snapshot(self):
        # The stream completed between the restart and the subscription: the
        # atomic snapshot already qualifies, so a valid readiness event can
        # never be lost by subscribing after the Start/restart.
        self.coordinator.hold('test')
        baseline = self.coordinator.stream_baseline()
        self.assertTrue(self.coordinator.restart_stream().accepted)
        self.sink.complete_restart()
        self.assertEqual(
            self.coordinator.wait_stream_ready(baseline, timeout=WAIT), 'ready')

    def test_transient_disconnect_reconnects_with_a_fresh_snapshot(self):
        self.coordinator.hold('test')
        baseline = self.coordinator.stream_baseline()
        self.assertTrue(self.coordinator.restart_stream().accepted)
        result = []
        waiter = threading.Thread(target=lambda: result.append(
            self.coordinator.wait_stream_ready(baseline, timeout=WAIT)))
        waiter.start()
        self.assertTrue(self._wait_for_subscriber())
        self.sink.stop()                      # the sink dies mid-wait...
        self.sink.start()                     # ...and is replaced
        self.assertTrue(self._wait_for_subscriber())   # resubscribed
        # The fresh snapshot says the restart is still in flight; only the
        # sink's own completion event satisfies readiness.
        self.sink.complete_restart()
        waiter.join(WAIT)
        self.assertEqual(result, ['ready'])

    def test_unsupported_event_protocol_fails_explicitly(self):
        # A sink without the event capability (an older binary): readiness
        # fails EXPLICITLY -- it is never silently polled, the gate stays
        # held, and the diagnostic names the explicit legacy mode.
        self.sink.stop()
        self.sink = NativeFakeSink(self.path, supports_stream=True,
                                   supports_events=False)
        self.sink.start()
        try:
            self.assertTrue(self.coordinator.hold('test'))    # STREAM works
            baseline = self.coordinator.stream_baseline()
            self.assertIsNotNone(baseline)
            self.assertEqual(
                self.coordinator.wait_stream_ready(baseline, timeout=WAIT),
                'unsupported')
        finally:
            self.sink.stop()
            self.sink = NativeFakeSink(self.path)
            self.sink.start()

    def test_wait_reports_cancelled_and_unavailable(self):
        # Cancellation is honoured immediately -- before anything is sent.
        self.assertEqual(self.coordinator.wait_stream_ready(1, cancelled=lambda: True),
                         'cancelled')
        self.sink.stop()
        # The sink never answers at all: unavailable control communication,
        # distinguishable from a readiness timeout.
        self.assertEqual(self.coordinator.wait_stream_ready(1, timeout=0.5),
                         'unavailable')
        self.sink.start()

    def test_explicit_poll_mode_is_honoured_and_logged(self):
        # READY_MODE='poll' is the documented legacy escape hatch: it works,
        # it uses STREAM queries, and it says so in the log.
        coordinator, logger = make_coordinator(self.path, ready_mode='poll')
        try:
            coordinator.hold('test')
            baseline = coordinator.stream_baseline()
            self.assertTrue(coordinator.restart_stream().accepted)
            result = []
            waiter = threading.Thread(target=lambda: result.append(
                coordinator.wait_stream_ready(baseline, timeout=WAIT)))
            waiter.start()
            # The legacy wait LEARNS readiness by asking STREAM.
            self.assertTrue(self.sink.stream_query_event.wait(WAIT))
            self.sink.complete_restart()
            waiter.join(WAIT)
            self.assertEqual(result, ['ready'])
            self.assertGreater(self.sink.stream_queries, 0)
            self.assertTrue(any('legacy STREAM polling' in msg
                                for _lvl, msg in logger.records))
        finally:
            coordinator.shutdown()

    def _wait_for_subscriber(self, timeout=WAIT):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if self.sink.subscriber_count() > 0:
                return True
            time.sleep(0.01)
        return False

    def test_release_with_a_current_token_is_acknowledged(self):
        self.coordinator.hold('test')
        token = self.coordinator.hold_token()
        self.assertEqual(self.coordinator.release_if_current(token, lambda: True, 'test'), 'released')
        self.assertEqual(self.coordinator.held_by_us(), False)
        self.assertIsNone(self.coordinator.hold_token())
        self.assertIsNone(self.coordinator.stream_baseline())

    def test_a_newer_hold_makes_an_older_release_stale_and_sends_nothing(self):
        self.coordinator.hold('first')
        old = self.coordinator.hold_token()
        self.coordinator.hold('second')                       # a newer close
        self.assertEqual(self.coordinator.release_if_current(old, None, 'obsolete'), 'stale')
        self.assertEqual(self.sink.wire_gate_commands(), ['HOLD', 'HOLD'])   # RELEASE never sent
        self.assertTrue(self.sink.held)
        self.assertEqual(self.coordinator.held_by_us(), True)

    def test_the_release_guard_is_checked_before_the_wire_request(self):
        self.coordinator.hold('test')
        token = self.coordinator.hold_token()
        self.assertEqual(self.coordinator.release_if_current(token, lambda: False, 'x'), 'stale')
        self.assertEqual(self.sink.wire_gate_commands(), ['HOLD'])
        # A guard that raises is treated as stale, never as permission.
        def boom():
            raise RuntimeError('guard failed')
        self.assertEqual(self.coordinator.release_if_current(token, boom, 'x'), 'stale')
        self.assertEqual(self.sink.wire_gate_commands(), ['HOLD'])

    def test_hold_and_release_are_serialized(self):
        # A RELEASE is in flight on the wire (the sink parks its answer); a
        # concurrent hold must wait for it, so the wire order is RELEASE, HOLD
        # and the final sink state is HELD (the newer close wins).
        self.coordinator.hold('first')
        token = self.coordinator.hold_token()
        self.sink.release_blocker = threading.Event()
        release_result = []
        releaser = threading.Thread(target=lambda: release_result.append(
            self.coordinator.release_if_current(token, None, 'late')))
        releaser.start()
        self.assertTrue(self.sink.release_started.wait(WAIT))
        hold_result = []
        holder = threading.Thread(target=lambda: hold_result.append(self.coordinator.hold('newer')))
        holder.start()
        self.assertEqual(self.sink.wire_gate_commands(), ['HOLD', 'RELEASE'])   # newer HOLD not sent yet
        self.sink.release_blocker.set()
        releaser.join(WAIT)
        holder.join(WAIT)
        self.assertEqual(release_result, ['released'])
        self.assertEqual(hold_result, [True])
        self.assertEqual(self.sink.wire_gate_commands(), ['HOLD', 'RELEASE', 'HOLD'])
        self.assertTrue(self.sink.held)

    def test_restart_mode_resolution(self):
        c, _ = make_coordinator(self.path, restart_via='gatt')
        self.assertEqual(c.resolve_restart_mode(), 'gatt')
        self.assertNotIn('STREAM', self.sink.received)          # gatt never probes the stream
        c.shutdown()
        self.assertEqual(self.coordinator.resolve_restart_mode(), 'native')   # auto + supported

    def test_gate_only_sink_resolution(self):
        self.sink.supports_stream = False
        self.assertEqual(self.coordinator.resolve_restart_mode(), 'gatt')     # auto -> gatt
        self.assertIs(self.coordinator.stream_supported, False)
        native, _ = make_coordinator(self.path, restart_via='native')
        self.assertIsNone(native.resolve_restart_mode())                      # cannot be honoured
        native.shutdown()
        # The gate itself keeps working on that sink.
        self.assertTrue(self.coordinator.hold('test'))
        self.assertIsNone(self.coordinator.stream_baseline())

    def test_sink_process_restart_reprobes_the_capability(self):
        self.assertEqual(self.coordinator.resolve_restart_mode(), 'native')
        self.sink.stop()
        self.assertIsNone(self.coordinator.query_state())                     # socket gone
        self.assertIsNone(self.coordinator.stream_supported)                  # unknown again
        replacement = NativeFakeSink(self.path, supports_stream=False)
        replacement.start()
        try:
            self.assertEqual(self.coordinator.resolve_restart_mode(), 'gatt')
            self.assertIs(self.coordinator.stream_supported, False)
        finally:
            replacement.stop()
        self.sink = NativeFakeSink(self.path)
        self.sink.start()

    def test_missing_socket_is_unavailable_not_native(self):
        self.sink.stop()
        c, _ = make_coordinator(self.path)
        self.assertIsNone(c.resolve_restart_mode())
        self.assertFalse(c.hold('test'))
        c.shutdown()
        self.sink.start()


class TestCoordinatorShutdownRelease(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.path = os.path.join(self.tmp.name, 'control.sock')

    def tearDown(self):
        self.tmp.cleanup()

    def _run(self, supports_stream, stream_state):
        sink = NativeFakeSink(self.path, supports_stream=supports_stream)
        sink.start()
        coordinator, logger = make_coordinator(self.path)
        try:
            self.assertTrue(coordinator.hold('test'))
            sink.stream_state = stream_state
            coordinator.shutdown()
            return sink, logger
        finally:
            sink.stop()

    def test_shutdown_releases_when_the_stream_is_ready(self):
        sink, _ = self._run(True, 'STREAMING')
        self.assertEqual(sink.wire_gate_commands(), ['HOLD', 'RELEASE'])

    def test_shutdown_leaves_the_gate_held_for_a_stream_that_is_not_ready(self):
        sink, logger = self._run(True, 'STARTING')
        self.assertEqual(sink.wire_gate_commands(), ['HOLD'])
        self.assertTrue(any('stays held' in msg for _lvl, msg in logger.records))

    def test_shutdown_on_a_gate_only_sink_keeps_the_legacy_release(self):
        sink, _ = self._run(False, 'STREAMING')
        self.assertEqual(sink.wire_gate_commands(), ['HOLD', 'RELEASE'])


if __name__ == '__main__':
    unittest.main(verbosity=2)
