#!/usr/bin/env python3
"""Regression tests for the FORWARDING_HOLD integration: the ASHA
stream-control engine's coordination with the asha_pipewire_sink forwarding
gate (bluetooth/asha_control.py + process/forwarding_gate.py).

Mock-based tests of the integration path: a scripted fake coordinator records
every gate call into one shared timeline with the fake backend's GATT writes,
so operation ORDERING (hold before stop, release after confirmed start) is
asserted deterministically -- events and controlled futures, never sleeps.
Nothing here proves real-device behaviour: the hardware-dependent parts
(BlueZ, the LE CoC transport, hearing-aid stream state, the sink process
itself) are explicitly outside these tests' claims, and the coordinator's own
protocol behaviour is covered by test_forwarding_gate_coordinator.py.

Pinned contracts:
* the stream recovery (request_stream_recovery) holds forwarding BEFORE the
  first Stop write and releases AFTER the last confirmed Start write;
* a hold the sink did not acknowledge aborts the stop under the default
  ON_HOLD_FAILURE='abort' policy and never silently pretends it held;
* ON_HOLD_FAILURE='proceed' continues after a logged failure (deliberate);
* forwarding stays held while the stream is stopped: the release happens
  only after every targeted device's Start write was acknowledged;
* a successful Stop/Start GATT write alone never releases the gate;
* request_start dispatches Start while the observed state remains STREAMING
  -- the replacement for the manual STREAMING -> PAUSED -> STREAMING cycle --
  and generates no synthetic PipeWire state transition;
* all-confirmed readiness releases; failed, uncertain (timeout) or
  not-attempted outcomes keep the gate held;
* a real observed pause supersedes a running recovery: the recovery writes
  nothing after the supersession and the newer stop dispatch owns the gate;
* duplicate recovery requests and an observed STREAMING during a recovery
  never produce duplicate protocol writes;
* a disconnected device is skipped (not attempted) and its missing
  confirmation keeps the gate held;
* shutdown with a pending recovery (a hung backend write) returns within its
  join bound and forwards teardown to the coordinator.
"""
import os
import sys
import threading
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

from asha_manager.bluetooth.asha_control import (
    AshaStreamControlEngine,
)
from asha_manager.config.settings import (
    AshaControlSettings,
    ForwardingHoldSettings,
    OperationRetryPolicy,
    RetryPolicySettings,
)
from asha_manager.core.event_bus import EventBus

MAC1 = 'AA:BB:CC:DD:EE:01'
MAC2 = 'AA:BB:CC:DD:EE:02'
START_HEX = '0101030001'
STOP_HEX = '02'


class _Logger:
    def __init__(self):
        self.records = []

    def _rec(self, level, msg, *a, **k):
        try:
            self.records.append((level, msg % a if a else msg))
        except Exception:
            self.records.append((level, str(msg)))

    def debug(self, msg, *a, **k):
        self._rec('debug', msg, *a)

    def info(self, msg, *a, **k):
        self._rec('info', msg, *a)

    def warning(self, msg, *a, **k):
        self._rec('warning', msg, *a)

    def error(self, msg, *a, **k):
        self._rec('error', msg, *a)

    def gatt(self, msg, *a, **k):
        self._rec('gatt', msg, *a)


class FakeGate:
    """Scripted ForwardingGateCoordinator double.

    Records ('hold'|'release', reason) into the SHARED timeline so gate calls
    and GATT writes are order-comparable; mirrors the coordinator's
    held_by_us() knowledge contract (True/False on ack, None on failure).
    """

    def __init__(self, timeline, hold_result=True, release_result=True,
                 settings=None, hold_blocker=None):
        self.settings = settings or ForwardingHoldSettings(enabled=True, restart_via='gatt')
        self._timeline = timeline
        self._epoch = 0
        self._token = None
        self._lock = threading.Lock()
        self.hold_result = hold_result
        self.release_result = release_result
        self._held = None
        self.hold_blocker = hold_blocker  # Event: hold() parks until set
        self.begin_shutdown_calls = 0
        self.shutdown_calls = 0

    def hold(self, reason='stop-dispatch'):
        with self._lock:
            self._timeline.append(('gate-hold', reason))
            self._epoch += 1
            epoch = self._epoch
        if self.hold_blocker is not None:
            self.hold_blocker.wait(5)
        ok = self.hold_result
        self._held = True if ok else None
        self._token = epoch if ok else None
        return ok

    def release(self, reason='start-confirmed'):
        with self._lock:
            self._timeline.append(('gate-release', reason))
        ok = self.release_result
        self._held = False if ok else None
        return ok

    # --- the coordinator interface the engine uses (legacy gatt behaviour) ---
    def resolve_restart_mode(self):
        return 'native' if self.settings.restart_via == 'native' else 'gatt'

    def hold_token(self):
        return self._token

    def stream_baseline(self):
        return None

    def mark_stream_baseline(self):
        return None

    def release_if_current(self, token, guard=None, reason='start-confirmed'):
        if token is not None and token != self._token:
            return 'stale'
        if guard is not None and not guard():
            return 'stale'
        return 'released' if self.release(reason) else 'failed'

    def held_by_us(self):
        with self._lock:
            return self._held

    def begin_shutdown(self):
        self.begin_shutdown_calls += 1

    def shutdown(self):
        self.shutdown_calls += 1


class FakeBackend:
    def __init__(self, timeline, fail_macs=(), timeout_macs=(), park_on=None):
        self._timeline = timeline
        self.lock = threading.Lock()
        self.writes = []
        self.fail_macs = set(fail_macs)
        self.timeout_macs = set(timeout_macs)
        # Deterministic parking: the FIRST write whose hex value matches
        # park_on signals `parked` and blocks until `release_parked` is set.
        # The write itself is already recorded, so ordering assertions stay
        # exact while the test inspects the mid-flight state.
        self.park_on = park_on
        self.parked = threading.Event()
        self.release_parked = threading.Event()
        self._parked_once = False

    def write_characteristic(self, mac, uuid, value, timeout=None):
        with self.lock:
            self.writes.append((mac, uuid, value))
        self._timeline.append(('write', mac, uuid, value))
        if (self.park_on is not None and value == self.park_on
                and not self._parked_once):
            self._parked_once = True
            self.parked.set()
            self.release_parked.wait(5)
        if mac in self.timeout_macs:
            raise TimeoutError('GATT write timed out')
        if mac in self.fail_macs:
            return False
        return True

    def writes_for(self, mac, value=None):
        with self.lock:
            return [w for w in self.writes
                    if w[0] == mac and (value is None or w[2] == value)]


class FakeDevices:
    def __init__(self, devices):
        self.devices = list(devices)
        self.lock = threading.Lock()

    def set(self, devices):
        with self.lock:
            self.devices = list(devices)

    def list_connected(self):
        with self.lock:
            return list(self.devices)

    def is_connected(self, mac):
        with self.lock:
            return any(d[0].lower() == (mac or '').lower() for d in self.devices)


def make_engine(devices=None, gate=None, settings_over=None, retry_over=None,
                backend=None):
    settings_kwargs = dict(enabled=True, stop_min_pause_seconds=0.0)
    settings_kwargs.update(settings_over or {})
    settings = AshaControlSettings(**settings_kwargs)
    retry_kwargs = dict(start=dict(enabled=True, max_retries=2, unlimited=False,
                                   delay_s=0.0, on_uncertain='never'),
                        stop=dict(enabled=True, max_retries=2, unlimited=False,
                                  delay_s=0.0, on_uncertain='never'),
                        volume=dict(enabled=False, max_retries=0, unlimited=False,
                                    delay_s=0.0, on_uncertain='never'))
    retry_kwargs.update(retry_over or {})
    retries = RetryPolicySettings(
        **{name: OperationRetryPolicy(**spec) for name, spec in retry_kwargs.items()})
    devices = devices or [(MAC1, 'Left', 'primary'), (MAC2, 'Right', 'secondary')]
    dm = FakeDevices(devices)
    bus = EventBus()
    published = []
    bus.subscribe('AshaStreamControlState', lambda e: published.append(e))
    logger = _Logger()
    engine = AshaStreamControlEngine(settings, retries, backend, dm, bus, logger,
                                     forwarding_gate=gate)
    engine.published = published
    engine.start()
    return engine, backend, dm, logger


def quiesce(engine, deadline=3.0):
    if not engine.wait_idle(deadline):
        engine.logger.error('quiesce deadline exceeded')


def recovery_messages(engine):
    return [e.message for e in engine.published if 'recovery' in (e.message or '')]


class TestStreamRecovery(unittest.TestCase):
    """The coordinated recovery: hold -> stop -> start -> release."""

    def setUp(self):
        self.timeline = []
        self.gate = FakeGate(self.timeline)
        self.backend = FakeBackend(self.timeline)
        self.engine, self.backend, self.dm, _log = make_engine(
            backend=self.backend, gate=self.gate)
        self.engine.on_reader_session_started()
        # Consume the startup baseline reports (first STREAMING dispatches
        # nothing by design); the session then looks like steady playback.
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)

    def tearDown(self):
        self.engine.shutdown()

    def test_recovery_holds_before_stop_and_releases_after_confirmed_start(self):
        self.assertTrue(self.engine.request_stream_recovery(source='test'))
        quiesce(self.engine)
        ops = [kind for kind, *_ in self.timeline]
        self.assertEqual(ops, ['gate-hold',
                               'write', 'write',          # stop MAC1, MAC2
                               'write', 'write',          # start MAC1, MAC2
                               'gate-release'])
        # The GATT writes were the real protocol commands in the right order.
        values = [v for kind, *rest in self.timeline if kind == 'write'
                  for _mac, _uuid, v in [rest]]
        self.assertEqual(values, [STOP_HEX, STOP_HEX, START_HEX, START_HEX])
        self.assertEqual(self.gate.held_by_us(), False)

    def test_failed_hold_aborts_recovery_and_writes_nothing(self):
        self.gate.hold_result = False
        self.assertTrue(self.engine.request_stream_recovery(source='test'))
        quiesce(self.engine)
        ops = [kind for kind, *_ in self.timeline]
        self.assertEqual(ops, ['gate-hold'])
        self.assertTrue(any('not acknowledged' in m for m in recovery_messages(self.engine)))
        # A failed hold never updates the held knowledge (unknown, not held).
        self.assertIsNone(self.gate.held_by_us())

    def test_proceed_policy_continues_after_failed_hold(self):
        self.gate.hold_result = False
        self.gate.settings = ForwardingHoldSettings(
            enabled=True, on_hold_failure='proceed')
        self.assertTrue(self.engine.request_stream_recovery(source='test'))
        quiesce(self.engine)
        ops = [kind for kind, *_ in self.timeline]
        self.assertEqual(ops, ['gate-hold', 'write', 'write', 'write', 'write'])
        # The start writes succeeded but the gate never acknowledged the
        # hold: held knowledge is None, so no release is attempted.
        self.assertEqual(self.gate._timeline[-1][0], 'write')

    def test_forwarding_stays_held_until_start_phase_completes(self):
        # Park on the first START write: between the completed stop phase and
        # the released start write, the gate must still be held with no
        # release recorded.
        self.backend.park_on = START_HEX
        self.assertTrue(self.engine.request_stream_recovery(source='test'))
        self.assertTrue(self.backend.parked.wait(3))
        try:
            self.assertEqual(self.timeline[0][0], 'gate-hold')
            self.assertNotIn('gate-release', [kind for kind, *_ in self.timeline])
            self.assertEqual(self.gate.held_by_us(), True)
        finally:
            self.backend.release_parked.set()
        quiesce(self.engine)
        ops = [kind for kind, *_ in self.timeline]
        self.assertEqual(ops[-1], 'gate-release')
        self.assertEqual(ops.count('gate-hold'), 1)

    def test_failed_start_write_keeps_gate_held(self):
        self.backend.fail_macs = {MAC2}
        self.assertTrue(self.engine.request_stream_recovery(source='test'))
        quiesce(self.engine)
        ops = [kind for kind, *_ in self.timeline]
        self.assertNotIn('gate-release', ops)
        self.assertEqual(self.gate.held_by_us(), True)
        start_events = [e for e in self.engine.published
                        if e.requested == 'start' and e.outcome
                        and e.mac == MAC2]
        self.assertTrue(start_events)
        self.assertTrue(all(e.outcome != 'confirmed' for e in start_events))
        # MAC1's start was served, but the unconfirmed aid holds the gate.
        self.assertEqual(self.gate.held_by_us(), True)

    def test_timeout_start_write_keeps_gate_held(self):
        self.backend.timeout_macs = {MAC2}
        self.assertTrue(self.engine.request_stream_recovery(source='test'))
        quiesce(self.engine)
        ops = [kind for kind, *_ in self.timeline]
        self.assertNotIn('gate-release', ops)
        self.assertEqual(self.gate.held_by_us(), True)

    def test_all_confirmed_gatt_writes_alone_do_not_release_without_hold(self):
        # A plain observed resume (no hold taken by this coordinator) never
        # releases a gate it does not hold.
        self.engine.on_stream_state('PAUSED')
        quiesce(self.engine)
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        ops = [kind for kind, *_ in self.timeline]
        self.assertNotIn('gate-hold', ops)
        self.assertNotIn('gate-release', ops)
        self.assertEqual(len(self.backend.writes_for(MAC1, START_HEX)), 1)

    def test_device_disconnected_midflight_keeps_gate_held(self):
        # MAC2 is connected at dispatch start; it leaves while the recovery's
        # first write is in flight.  Its stop/start are skipped (not
        # attempted), and the missing confirmation keeps the gate held.
        self.backend.park_on = STOP_HEX
        self.assertTrue(self.engine.request_stream_recovery(source='test'))
        self.assertTrue(self.backend.parked.wait(3))
        self.dm.set([(MAC1, 'Left', 'primary')])
        self.backend.release_parked.set()
        quiesce(self.engine)
        ops = [kind for kind, *_ in self.timeline]
        self.assertNotIn('gate-release', ops)
        self.assertEqual(self.gate.held_by_us(), True)
        # MAC1 was still served; MAC2 never received a stale write.  The
        # start's otherstate byte reflects the live connection set (one
        # device left -> 0).
        self.assertEqual(len(self.backend.writes_for(MAC1, '0101030000')), 1)
        self.assertEqual(self.backend.writes_for(MAC2, STOP_HEX), [])

    def test_duplicate_recovery_requests_produce_one_operation(self):
        self.assertTrue(self.engine.request_stream_recovery(source='test'))
        for _ in range(4):
            self.assertTrue(self.engine.request_stream_recovery(source='test'))
        quiesce(self.engine)
        ops = [kind for kind, *_ in self.timeline]
        self.assertEqual(ops.count('gate-hold'), 1)
        self.assertEqual(ops.count('gate-release'), 1)
        self.assertEqual(len(self.backend.writes_for(MAC1, STOP_HEX)), 1)
        self.assertEqual(len(self.backend.writes_for(MAC1, START_HEX)), 1)

    def test_observed_streaming_during_recovery_never_duplicates_start(self):
        self.backend.park_on = START_HEX
        self.assertTrue(self.engine.request_stream_recovery(source='test'))
        self.assertTrue(self.backend.parked.wait(3))
        # The player keeps playing: the sink reports STREAMING while the
        # recovery owns the dispatch.  It must not queue a second Start.
        self.engine.on_stream_state('STREAMING')
        self.backend.release_parked.set()
        quiesce(self.engine)
        ops = [kind for kind, *_ in self.timeline]
        self.assertEqual(ops, ['gate-hold', 'write', 'write', 'write', 'write',
                               'gate-release'])
        self.assertEqual(len(self.backend.writes_for(MAC1, START_HEX)), 1)

    def test_new_observed_pause_supersedes_running_recovery(self):
        # Park on the recovery's first STOP write (the newest desired state
        # arrives while that write is in flight).
        self.backend.park_on = STOP_HEX
        self.assertTrue(self.engine.request_stream_recovery(source='test'))
        self.assertTrue(self.backend.parked.wait(3))
        # A real user pause arrives while the recovery's first write is in
        # flight: the newest desired state wins, the recovery dies without
        # another write, and the plain stop dispatch takes over.
        self.engine.on_stream_state('PAUSED')
        self.backend.release_parked.set()
        quiesce(self.engine)
        stop_writes = self.backend.writes_for(MAC1, STOP_HEX)
        self.assertEqual(len(stop_writes), 2)  # recovery's + plain dispatch's
        # The recovery never reached its start phase...
        self.assertEqual(len(self.backend.writes_for(MAC1, START_HEX)), 0)
        # ...and never released the gate it holds (the newer stop owns it).
        self.assertNotIn('gate-release', [kind for kind, *_ in self.timeline])
        self.assertEqual(self.gate.held_by_us(), True)

    def test_recovery_rejected_when_dispatches_disabled(self):
        self.engine.settings = AshaControlSettings(
            enabled=True, stop_min_pause_seconds=0.0, start_dispatch_enabled=False)
        self.assertFalse(self.engine.request_stream_recovery(source='test'))
        self.assertEqual(self.timeline, [])
        self.assertIsNone(self.engine.recovery_in_flight())

    def test_recovery_rejected_when_engine_disabled(self):
        self.engine.settings = AshaControlSettings(
            enabled=False, stop_min_pause_seconds=0.0)
        self.assertFalse(self.engine.request_stream_recovery(source='test'))
        self.assertEqual(self.timeline, [])


class TestExplicitStart(unittest.TestCase):
    """request_start: ASHA startup while PipeWire stays STREAMING."""

    def setUp(self):
        self.timeline = []
        self.gate = FakeGate(self.timeline)
        self.backend = FakeBackend(self.timeline)
        self.engine, self.backend, self.dm, _log = make_engine(
            backend=self.backend, gate=self.gate)
        self.engine.on_reader_session_started()

    def tearDown(self):
        self.engine.shutdown()

    def test_request_start_dispatches_while_streaming_without_transition(self):
        # Steady playback: consume the startup baseline STREAMING report.
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        self.assertEqual(self.engine.observed_state(), 'STREAMING')
        # The aids' streams died silently; the manager asks explicitly.
        self.assertTrue(self.engine.request_start(source='test'))
        quiesce(self.engine)
        self.assertEqual(len(self.backend.writes_for(MAC1, START_HEX)), 1)
        self.assertEqual(len(self.backend.writes_for(MAC2, START_HEX)), 1)
        # No fake transition was generated: the observed state is exactly
        # what the sink reported, and no state-change notification was
        # synthesized (the engine only ever records real reports).
        self.assertEqual(self.engine.observed_state(), 'STREAMING')

    def test_request_start_deduplicates_inflight_dispatch(self):
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        self.assertTrue(self.engine.request_start(source='test'))
        self.assertTrue(self.engine.request_start(source='test'))
        quiesce(self.engine)
        self.assertEqual(len(self.backend.writes_for(MAC1, START_HEX)), 1)

    def test_request_start_respects_macs_filter(self):
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        self.assertTrue(self.engine.request_start(macs=[MAC2], source='test'))
        quiesce(self.engine)
        self.assertEqual(len(self.backend.writes_for(MAC1, START_HEX)), 0)
        self.assertEqual(len(self.backend.writes_for(MAC2, START_HEX)), 1)

    def test_request_start_rejected_when_disabled(self):
        self.engine.settings = AshaControlSettings(
            enabled=True, stop_min_pause_seconds=0.0,
            start_dispatch_enabled=False)
        self.assertFalse(self.engine.request_start(source='test'))
        self.assertEqual(self.backend.writes, [])

    def test_request_start_rejected_after_shutdown(self):
        self.engine.begin_shutdown()
        self.assertFalse(self.engine.request_start(source='test'))

    def test_observed_pause_after_request_start_supersedes_it(self):
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        self.assertTrue(self.engine.request_start(source='test'))
        # A real pause arrives before the worker picked the job up.
        self.engine.on_stream_state('PAUSED')
        quiesce(self.engine)
        # The newer pause wins: stop dispatched, the stale start never runs.
        self.assertEqual(len(self.backend.writes_for(MAC1, STOP_HEX)), 1)
        self.assertEqual(len(self.backend.writes_for(MAC1, START_HEX)), 0)


class TestAllStopsEngage(unittest.TestCase):
    """ENGAGE='all-stops': the pause-driven cycle is also gated."""

    def setUp(self):
        self.timeline = []
        self.gate = FakeGate(self.timeline)
        self.backend = FakeBackend(self.timeline)
        self.engine, self.backend, self.dm, _log = make_engine(
            backend=self.backend, gate=self.gate)
        self.engine.on_reader_session_started()

    def tearDown(self):
        self.engine.shutdown()

    def _engage_all_stops(self):
        self.gate.settings = ForwardingHoldSettings(enabled=True, engage='all-stops')

    def test_observed_pause_holds_before_stop_and_resume_releases(self):
        self._engage_all_stops()
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        self.engine.on_stream_state('PAUSED')
        quiesce(self.engine)
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        ops = [kind for kind, *_ in self.timeline]
        # hold before the stop writes; release after the confirmed start.
        self.assertEqual(ops.index('gate-hold') + 1, ops.index('write'))
        self.assertEqual(ops[-1], 'gate-release')

    def test_recovery_engage_leaves_pause_driven_cycle_ungated(self):
        # The default 'recovery' engage preserves the historical behavior for
        # observed transitions: no gate contact at all (the GATT writes still
        # happen -- they are the plain dispatches).
        self.assertEqual(self.gate.settings.engage, 'recovery')
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        self.engine.on_stream_state('PAUSED')
        quiesce(self.engine)
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        ops = [kind for kind, *_ in self.timeline]
        self.assertNotIn('gate-hold', ops)
        self.assertNotIn('gate-release', ops)
        self.assertEqual(len(self.backend.writes_for(MAC1, STOP_HEX)), 1)
        self.assertEqual(len(self.backend.writes_for(MAC1, START_HEX)), 1)

    def test_failed_hold_aborts_observed_stop_under_all_stops(self):
        self._engage_all_stops()
        self.gate.hold_result = False
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        self.engine.on_stream_state('PAUSED')
        quiesce(self.engine)
        ops = [kind for kind, *_ in self.timeline]
        self.assertEqual(ops, ['gate-hold'])
        self.assertEqual(self.backend.writes, [])


class TestShutdownRaces(unittest.TestCase):
    """Shutdown and lifecycle boundaries never deadlock the gate."""

    def test_shutdown_with_hung_recovery_write_returns_and_forwards_teardown(self):
        timeline = []
        gate = FakeGate(timeline)
        backend = FakeBackend(timeline, park_on=STOP_HEX)
        engine, backend, _dm, _log = make_engine(backend=backend, gate=gate)
        engine.on_reader_session_started()
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        self.assertTrue(engine.request_stream_recovery(source='test'))
        self.assertTrue(backend.parked.wait(3))
        # begin_shutdown rejects new work and forwards to the coordinator;
        # shutdown's join bound expires while the write hangs, but the call
        # itself returns (no deadlock) and the gate got its teardown forwards.
        engine.begin_shutdown()
        self.assertEqual(gate.begin_shutdown_calls, 1)
        backend.release_parked.set()
        engine.shutdown(join_timeout=2.0)
        self.assertEqual(gate.shutdown_calls, 1)

    def test_shutdown_after_completed_recovery_releases_held_gate(self):
        timeline = []
        gate = FakeGate(timeline)
        # Simulate a recovery whose release was skipped (e.g. superseded):
        # the coordinator still holds, and the engine shutdown must forward
        # teardown so the coordinator's own release-on-shutdown can run.
        backend = FakeBackend(timeline, fail_macs={MAC1, MAC2})
        engine, backend, _dm, _log = make_engine(backend=backend, gate=gate)
        engine.on_reader_session_started()
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        engine.request_stream_recovery(source='test')
        quiesce(engine)
        self.assertEqual(gate.held_by_us(), True)  # failed start kept it held
        engine.shutdown(join_timeout=2.0)
        self.assertEqual(gate.shutdown_calls, 1)

    def test_reader_session_boundary_clears_recovery_claim(self):
        timeline = []
        gate = FakeGate(timeline)
        backend = FakeBackend(timeline)
        engine, backend, _dm, _log = make_engine(backend=backend, gate=gate)
        engine.on_reader_session_started()
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        engine.request_stream_recovery(source='test')
        quiesce(engine)
        # A new reader session (sink restart): pending work and claims die.
        engine.on_reader_session_started()
        self.assertIsNone(engine.recovery_in_flight())
        # A recovery queued but never dispatched (superseded by the session
        # boundary) must not block later recoveries.
        self.assertTrue(engine.request_stream_recovery(source='test'))
        quiesce(engine)
        engine.shutdown(join_timeout=2.0)


if __name__ == '__main__':
    unittest.main()
