#!/usr/bin/env python3
"""Regression tests for the ASHA stream-control engine
(bluetooth/asha_control.py): PipeWire stream-state driven Start/Stop.

Mock-based tests of the integration path: a fake backend records every
write_characteristic call, a fake DeviceManager supplies the connected
devices, and the real EventBus publishes the real events.  Nothing here
proves real-device behaviour; the hardware-dependent parts (BlueZ, the LE
CoC transport, hearing-aid status) are explicitly outside these tests'
claims.

Pinned contracts:
* STREAMING -> Start (0x01 + codec/audiotype/volume/otherstate) per connected
  device, PAUSED -> Stop (0x02), through the ONE canonical backend write;
* repeated identical notifications and same-state transitions never issue a
  duplicate command;
* a newer state invalidates a pending opposite command (generation counter):
  a delayed Start never executes after a newer paused event;
* unrelated state tokens are ignored;
* stream destruction / reader-session start resets the baseline to UNKNOWN
  (never misclassified as a pause) and discards pending work;
* the session baseline swallows the sink's startup reports both ways: the
  initial PAUSED report (before any STREAMING was observed) issues no Stop
  and the FIRST reported STREAMING issues no Start; commands begin with the
  first pause that follows an observed STREAMING;
* a failed GATT write never stops stream monitoring and never corrupts the
  observed state; retries follow RETRY.START_*/RETRY.STOP_* only;
* an outstanding Stop desire is released whenever the observed state moves
  on without a new command (short-pause discard, or a resume with Start
  dispatch disabled): every later pause interval of the reader session is
  decided on its own merits instead of coalescing against a stop that no
  longer stands;
* shutdown and device removal cancel pending work; one device's failure
  leaves the other device's result intact;
* a new ASHA device connection invalidates the outstanding reattempts
  (the additional attempts still scheduled by in-flight retry loops):
  each such loop ends 'cancelled' with no further write, while first
  attempts, the desired state, a pending deferred Stop and the stop-flag
  lifecycle are untouched, and loops registered after the new connection
  keep their policy;
* observed PipeWire state, requested command and write outcome are reported
  as distinct layers; a hearing aid's confirmed state is never claimed.
"""
import os
import sys
import threading
import time
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

from asha_manager.bluetooth.asha_control import (
    AshaStreamControlEngine,
)
from asha_manager.config.settings import AshaControlSettings, RetryPolicySettings
from asha_manager.core.event_bus import EventBus

MAC1 = 'AA:BB:CC:DD:EE:01'
MAC2 = 'AA:BB:CC:DD:EE:02'
CONTROL_ID = 'f0d4de7e-4a88-476c-9d9f-1937b0996cc0'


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


class FakeBackend:
    def __init__(self, fail_macs=(), timeout_macs=(), delay=None, hang=None):
        self.writes = []
        self.lock = threading.Lock()
        self.fail_macs = set(fail_macs)
        self.timeout_macs = set(timeout_macs)
        self.delay = delay
        self.hang = hang

    def write_characteristic(self, mac, uuid, value, timeout=None):
        with self.lock:
            self.writes.append((mac, uuid, value))
        if self.hang is not None:
            self.hang.wait()
        if self.delay:
            time.sleep(self.delay)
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


def make_engine(devices=None, settings_over=None, retry_over=None,
                backend=None, events=True):
    # stop_min_pause_seconds is pinned to 0.0 (immediate dispatch) so every
    # protocol/retry/lifecycle test below keeps its historical timing
    # semantics; the deferral itself is covered by TestStopMinPauseDebounce.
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
        **{name: __import__('asha_manager.config.settings', fromlist=['OperationRetryPolicy']).OperationRetryPolicy(**spec)
           for name, spec in retry_kwargs.items()})
    backend = backend or FakeBackend()
    devices = devices or [(MAC1, 'Left', 'primary'), (MAC2, 'Right', 'secondary')]
    dm = FakeDevices(devices)
    bus = EventBus()
    published = []
    bus.subscribe('AshaStreamControlState', lambda e: published.append(e))
    logger = _Logger()
    engine = AshaStreamControlEngine(settings, retries, backend, dm, bus, logger)
    engine.published = published
    engine.start()
    return engine, backend, dm, logger


def quiesce(engine, deadline=2.0):
    """Wait until the worker has processed everything queued so far."""
    if not engine.wait_idle(deadline):
        engine.logger.error('quiesce deadline exceeded')
    # One extra round-trip so a just-finished dispatch's trailing publish
    # (event_bus subscribers) is observable too.
    time.sleep(0.02)


class TestProtocolDispatch(unittest.TestCase):
    def setUp(self):
        self.engine, self.backend, self.dm, logger = make_engine()
        self.engine.on_reader_session_started()

    def tearDown(self):
        self.engine.shutdown()

    def test_streaming_issues_protocol_start_per_device(self):
        # The session's first reported STREAMING is the startup baseline and
        # dispatches nothing; consume it, then the post-baseline transition
        # dispatches Start per connected device.
        # Consume the startup baseline: the session's FIRST reported
        # STREAMING dispatches nothing by design; the following cycle
        # dispatches normally.
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        self.engine.on_stream_state('PAUSED')
        quiesce(self.engine)
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        # Two devices connected -> otherstate auto = 1.
        self.assertEqual(len(self.backend.writes_for(MAC1, '0101030001')), 1)
        self.assertEqual(len(self.backend.writes_for(MAC2, '0101030001')), 1)
        for mac, uuid, _v in self.backend.writes:
            self.assertEqual(uuid, CONTROL_ID)

    def test_paused_issues_stop_opcode_only(self):
        # The first PAUSED of a session is the startup baseline (no command);
        # consume it, then the post-baseline pause dispatches Stop only.
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        self.engine.on_stream_state('PAUSED')
        quiesce(self.engine)
        self.assertEqual(len(self.backend.writes_for(MAC1, '02')), 1)
        self.assertEqual(len(self.backend.writes_for(MAC2, '02')), 1)
        self.assertEqual(self.backend.writes_for(MAC1, '0101030001'), [])

    def test_repeated_identical_notification_issues_no_duplicate(self):
        for _ in range(4):
            self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        self.assertEqual(len(self.backend.writes_for(MAC1, '0101030001')), 1)

    def test_other_state_auto_reflects_session_size(self):
        self.dm.set([(MAC1, 'Left', 'primary')])
        # Consume the startup baseline: the session's FIRST reported
        # STREAMING dispatches nothing by design.
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        self.engine.on_stream_state('PAUSED')
        quiesce(self.engine)
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        # Only one device connected -> otherstate 0.
        self.assertEqual(len(self.backend.writes_for(MAC1, '0101030000')), 1)

    def test_configured_other_state_overrides_auto(self):
        engine, backend, _dm, _log = make_engine(settings_over={'other_state': 'not_connected'})
        engine.on_reader_session_started()
        try:
            # Consume the startup baseline: the session's FIRST reported
            # STREAMING dispatches nothing by design.
            engine.on_stream_state('STREAMING')
            quiesce(engine)
            engine.on_stream_state('PAUSED')
            quiesce(engine)
            engine.on_stream_state('STREAMING')
            quiesce(engine)
            self.assertEqual(len(backend.writes_for(MAC1, '0101030000')), 1)
        finally:
            engine.shutdown()

    def test_unrelated_state_token_ignored(self):
        self.engine.on_stream_state('CONNECTING')
        self.engine.on_stream_state(None)
        quiesce(self.engine)
        self.assertEqual(self.backend.writes, [])


class TestStaleAndRapidTransitions(unittest.TestCase):
    def setUp(self):
        self.engine, self.backend, self.dm, logger = make_engine()
        self.engine.on_reader_session_started()

    def tearDown(self):
        self.engine.shutdown()

    def test_pending_start_invalidated_by_newer_pause(self):
        # The backend blocks the Start write so the pause event lands while
        # the Start dispatch is in flight.  The session's first reported
        # STREAMING is the startup baseline and dispatches nothing, so the
        # baseline is consumed first (its Stop write completes before the
        # start-only hang below is installed).
        release = threading.Event()
        backend = FakeBackend()
        engine, backend, _dm, _log = make_engine(backend=backend)
        engine.on_reader_session_started()
        # Consume the startup baseline (first reported STREAMING dispatches
        # nothing) with a full cycle whose Stop completes before the
        # start-only park below is installed.
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        engine.on_stream_state('PAUSED')
        quiesce(engine)
        original_write = backend.write_characteristic

        def write(mac, uuid, value, timeout=None):
            if value == '0101030001':
                # Park the Start attempt until the pause event has been
                # processed.
                release.wait(2.0)
            return original_write(mac, uuid, value, timeout)

        backend.write_characteristic = write
        engine.on_stream_state('STREAMING')
        time.sleep(0.1)  # the Start worker is now parked inside the write
        engine.on_stream_state('PAUSED')
        release.set()
        quiesce(engine, deadline=3.0)
        try:
            engine.shutdown()
        except Exception:
            pass
        starts = backend.writes_for(MAC1, '0101030001')
        stops = backend.writes_for(MAC1, '02')
        # At most the in-flight Start happened; the newest desired state (stop)
        # always wins: after the obsolete Start completes it is reconciled by
        # exactly one more Stop (baseline Stop + convergence Stop = 2).
        self.assertLessEqual(len(starts), 1)
        self.assertEqual(len(stops), 2)

    def test_rapid_alternation_converges_without_command_flood(self):
        for state in ('STREAMING', 'PAUSED') * 3:
            self.engine.on_stream_state(state)
        quiesce(self.engine, deadline=3.0)
        # Coalescing: at most one write per (device, opcode) despite 6 events.
        self.assertLessEqual(len(self.backend.writes_for(MAC1, '0101030001')), 1)
        self.assertLessEqual(len(self.backend.writes_for(MAC1, '02')), 1)
        self.assertLessEqual(len(self.backend.writes_for(MAC2, '0101030001')), 1)
        self.assertLessEqual(len(self.backend.writes_for(MAC2, '02')), 1)

    def test_reader_session_start_resets_baseline_and_discards_pending(self):
        self.engine.on_stream_state('STREAMING')
        self.engine.on_reader_session_started()  # stream destroyed & recreated
        quiesce(self.engine)
        # No command may be issued from a stale desire; the baseline is
        # unknown until the first transition of the new stream.
        self.assertEqual(self.backend.writes, [])
        self.assertIsNone(self.engine.observed_state())
        self.assertIsNone(self.engine.desired_action())
        # The new session's first reported STREAMING is its startup baseline:
        # skipped again, exactly like the first one.
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        self.assertEqual(self.backend.writes, [])
        # A full reported cycle of the new session dispatches normally.
        self.engine.on_stream_state('PAUSED')
        quiesce(self.engine)
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        self.assertEqual(len(self.backend.writes_for(MAC1, '0101030001')), 1)

    def test_reader_session_stop_does_not_issue_stop_command(self):
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        self.backend.writes.clear()
        self.engine.on_reader_session_stopped()
        quiesce(self.engine)
        # A destroyed stream is not a pause: no Stop command is sent.
        self.assertEqual(self.backend.writes_for(MAC1, '02'), [])


class TestFailuresAndRetries(unittest.TestCase):
    def tearDown(self):
        for attr in ('engine',):
            engine = getattr(self, attr, None)
            if engine is not None:
                engine.shutdown()

    def test_gatt_failure_keeps_monitoring_and_follows_retry_policy(self):
        backend = FakeBackend(fail_macs={MAC1})
        self.engine, backend, _dm, _log = make_engine(backend=backend)
        self.engine.on_reader_session_started()
        # Consume the startup baseline (its Stop writes succeed), then the
        # post-baseline Start hits the failing device per the retry policy.
        # Consume the startup baseline: the session's FIRST reported
        # STREAMING dispatches nothing by design; the following cycle
        # dispatches normally.
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        self.engine.on_stream_state('PAUSED')
        quiesce(self.engine)
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        # max_retries=2 -> 3 attempts on the failing device.
        self.assertEqual(len(backend.writes_for(MAC1, '0101030001')), 3)
        # The successful device is unaffected.
        self.assertEqual(len(backend.writes_for(MAC2, '0101030001')), 1)
        # Monitoring continues: the next transition still dispatches.
        stops_before = len(backend.writes_for(MAC2, '02'))
        self.engine.on_stream_state('PAUSED')
        quiesce(self.engine)
        self.assertEqual(len(backend.writes_for(MAC2, '02')), stops_before + 1)

    def test_timeout_is_uncertain_and_not_repeated_by_default(self):
        backend = FakeBackend(timeout_macs={MAC1})
        self.engine, backend, _dm, _log = make_engine(backend=backend)
        self.engine.on_reader_session_started()
        # Consume the startup baseline: the session's FIRST reported
        # STREAMING dispatches nothing by design.
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        self.engine.on_stream_state('PAUSED')
        quiesce(self.engine)
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        self.assertEqual(len(backend.writes_for(MAC1, '0101030001')), 1)
        self.assertTrue(any('timed out' in m for _lvl, m in self.engine.logger.records
                            if isinstance(m, str)))

    def test_timeout_repeated_only_with_explicit_opt_in(self):
        backend = FakeBackend(timeout_macs={MAC1})
        self.engine, backend, _dm, _log = make_engine(
            backend=backend,
            retry_over={'start': dict(enabled=True, max_retries=1, unlimited=False,
                                      delay_s=0.0, on_uncertain='retry')})
        self.engine.on_reader_session_started()
        # Consume the startup baseline: the session's FIRST reported
        # STREAMING dispatches nothing by design.
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        self.engine.on_stream_state('PAUSED')
        quiesce(self.engine)
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        self.assertEqual(len(backend.writes_for(MAC1, '0101030001')), 2)

    def test_unlimited_start_retry_stops_when_desired_state_changes(self):
        backend = FakeBackend(fail_macs={MAC1})
        self.engine, backend, _dm, _log = make_engine(
            backend=backend,
            retry_over={'start': dict(enabled=True, max_retries=0, unlimited=True,
                                      delay_s=0.0, on_uncertain='never')})
        self.engine.on_reader_session_started()
        # Consume the startup baseline (first reported STREAMING dispatches
        # nothing) with a full cycle whose Stop completes; then isolate the
        # window under test.
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        self.engine.on_stream_state('PAUSED')
        quiesce(self.engine)
        backend.writes.clear()
        backend.hang = threading.Event()
        original_write = backend.write_characteristic

        def write(mac, uuid, value, timeout=None):
            if value == '0101030001':
                # Let the first attempt through, then park the retry loop
                # until the pause event has been processed.
                backend.hang.wait(2.0)
            return original_write(mac, uuid, value, timeout)

        backend.write_characteristic = write
        self.engine.on_stream_state('STREAMING')
        time.sleep(0.1)
        self.engine.on_stream_state('PAUSED')
        backend.hang.set()
        quiesce(self.engine, deadline=3.0)
        self.engine.shutdown()
        # MAC2 is healthy: its in-flight Start either completed or was
        # abandoned at the staleness gate, and the newest desired state (Stop)
        # was dispatched exactly once.
        self.assertLessEqual(len(backend.writes_for(MAC2, '0101030001')), 1)
        self.assertEqual(len(backend.writes_for(MAC2, '02')), 1)
        # The unlimited Start loop for the failing device was invalidated by
        # the newer pause: bounded attempts, no flood after the pause.
        self.assertLessEqual(len(backend.writes_for(MAC1, '0101030001')), 2)
        # MAC1's Stop follows its own (finite) policy: max_retries=2 -> 3 tries.
        self.assertEqual(len(backend.writes_for(MAC1, '02')), 3)

    def test_device_disconnect_cancels_only_that_device(self):
        backend = FakeBackend(fail_macs={MAC1})
        self.engine, backend, dm, _log = make_engine(backend=backend)
        self.engine.on_reader_session_started()
        # Consume the startup baseline (first reported STREAMING dispatches
        # nothing; its Stop completes with no hang yet), then isolate the
        # window under test.
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        self.engine.on_stream_state('PAUSED')
        quiesce(self.engine)
        backend.writes.clear()
        backend.hang = threading.Event()
        original_write = backend.write_characteristic

        def write(mac, uuid, value, timeout=None):
            # MAC2 completes; MAC1 parks until the disconnect is processed.
            if mac == MAC2:
                return original_write(mac, uuid, value, timeout)
            backend.hang.wait(2.0)
            return original_write(mac, uuid, value, timeout)

        backend.write_characteristic = write
        self.engine.on_stream_state('STREAMING')
        time.sleep(0.1)
        # Only MAC1 leaves the registry; MAC2 stays connected.
        dm.set([(MAC2, 'Right', 'secondary')])
        self.engine.on_device_disconnected(MAC1)
        backend.hang.set()
        quiesce(self.engine, deadline=3.0)
        self.engine.shutdown()
        # MAC2's write completed exactly once (otherstate recomputed for the
        # now-smaller session); MAC1 never got a second write after removal.
        self.assertEqual(len(backend.writes_for(MAC2, '0101030000')), 1)
        self.assertLessEqual(len(backend.writes_for(MAC1, '0101030001')), 1)


class TestLifecycleAndReporting(unittest.TestCase):
    def tearDown(self):
        engine = getattr(self, '_engine', None)
        if engine is not None:
            engine.shutdown()

    def test_disabled_by_default_issues_no_commands_but_tracks_state(self):
        engine, backend, _dm, _log = make_engine(settings_over={'enabled': False})
        self._engine = engine
        engine.on_reader_session_started()
        engine.on_stream_state('STREAMING')
        engine.on_stream_state('PAUSED')
        quiesce(engine)
        self.assertEqual(backend.writes, [])
        self.assertEqual(engine.observed_state(), 'PAUSED')
        # The state event still reports the observed layer with no command.
        self.assertTrue(any(e.observed == 'STREAMING' and e.requested == ''
                            for e in engine.published))

    def test_confirmed_state_is_never_claimed(self):
        engine, backend, _dm, _log = make_engine()
        self._engine = engine
        engine.on_reader_session_started()
        # Consume the startup baseline: the session's FIRST reported
        # STREAMING dispatches nothing by design; the following cycle
        # dispatches normally.
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        engine.on_stream_state('PAUSED')
        quiesce(engine)
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        confirmed_events = [e for e in engine.published if e.mac]
        self.assertTrue(confirmed_events)
        for e in confirmed_events:
            self.assertEqual(e.outcome, 'confirmed')
            self.assertIn('not confirmed', e.message)

    def test_report_state_events_false_silences_events_only(self):
        engine, backend, _dm, _log = make_engine(settings_over={'report_state_events': False})
        self._engine = engine
        engine.on_reader_session_started()
        # Consume the startup baseline: the session's FIRST reported
        # STREAMING dispatches nothing by design; the following cycle
        # dispatches normally.
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        engine.on_stream_state('PAUSED')
        quiesce(engine)
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        self.assertEqual(len(backend.writes_for(MAC1, '0101030001')), 1)
        self.assertEqual(engine.published, [])

    def test_shutdown_discards_pending_work(self):
        engine, backend, _dm, _log = make_engine()
        engine.on_reader_session_started()
        engine.begin_shutdown()
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        engine.shutdown()
        self.assertEqual(backend.writes, [])

    def test_retrigger_default_conservative(self):
        engine, backend, _dm, _log = make_engine()
        self._engine = engine
        engine.on_reader_session_started()
        # Consume the startup baseline: the session's FIRST reported
        # STREAMING dispatches nothing by design; the following cycle
        # dispatches normally.
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        engine.on_stream_state('PAUSED')
        quiesce(engine)
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        writes_before = len(backend.writes)
        engine.on_device_connected(MAC1)  # RETRIGGER_AFTER_RECONNECT=false
        quiesce(engine)
        self.assertEqual(len(backend.writes), writes_before)

    def test_retrigger_enabled_reissues_start_for_that_device_only(self):
        engine, backend, _dm, _log = make_engine(
            settings_over={'retrigger_after_reconnect': True})
        self._engine = engine
        engine.on_reader_session_started()
        # Consume the startup baseline: the session's FIRST reported
        # STREAMING dispatches nothing by design; the following cycle
        # dispatches normally.
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        engine.on_stream_state('PAUSED')
        quiesce(engine)
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        backend.writes.clear()
        engine.on_device_connected(MAC1)
        quiesce(engine)
        self.assertEqual(len(backend.writes_for(MAC1, '0101030001')), 1)
        self.assertEqual(backend.writes_for(MAC2), [])

    def test_retrigger_never_fires_for_stop_desire(self):
        engine, backend, _dm, _log = make_engine(
            settings_over={'retrigger_after_reconnect': True})
        self._engine = engine
        engine.on_reader_session_started()
        # Consume the startup baseline (the session's FIRST reported
        # STREAMING dispatches nothing); the post-baseline pause establishes
        # the Stop desire this test needs.
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        engine.on_stream_state('PAUSED')
        quiesce(engine)
        backend.writes.clear()
        engine.on_device_connected(MAC1)
        quiesce(engine)
        self.assertEqual(backend.writes, [])

    def test_deliberate_stop_is_not_undone_by_duplicate_paused_event(self):
        engine, backend, _dm, _log = make_engine()
        self._engine = engine
        engine.on_reader_session_started()
        # Consume the startup baseline: the session's FIRST reported
        # STREAMING dispatches nothing by design; the following cycle
        # dispatches normally.
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        engine.on_stream_state('PAUSED')
        quiesce(engine)
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        engine.on_stream_state('PAUSED')  # the user paused the stream
        quiesce(engine)
        n_stops = len(backend.writes_for(MAC1, '02'))
        # The baseline Stop plus this deliberate pause's Stop.
        self.assertEqual(n_stops, 2)
        # Repeated PAUSED notifications of the same (still desired) Stop must
        # not issue duplicate commands.
        engine.on_stream_state('PAUSED')
        engine.on_stream_state('PAUSED')
        quiesce(engine)
        self.assertEqual(len(backend.writes_for(MAC1, '02')), n_stops)
        # A real resume transition is a new observed state: Start fires once
        # (on top of the post-baseline Start from the consumption cycle).
        starts_before = len(backend.writes_for(MAC1, '0101030001'))
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        self.assertEqual(len(backend.writes_for(MAC1, '0101030001')), starts_before + 1)


class TestStopMinPauseDebounce(unittest.TestCase):
    """ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS: the Stop dispatch waits for the
    pause to hold; a PAUSED -> STREAMING duration shorter than the minimum
    never sends Stop.  0.0 (the make_engine default above) dispatches
    immediately -- the whole historical suite pins that path."""

    def tearDown(self):
        engine = getattr(self, '_engine', None)
        if engine is not None:
            engine.shutdown()

    def _engine_with(self, min_pause, **settings_over):
        engine, backend, _dm, _log = make_engine(
            settings_over={'stop_min_pause_seconds': min_pause, **settings_over})
        self._engine = engine
        engine.on_reader_session_started()
        engine.on_stream_state('STREAMING')  # consume the startup baseline
        quiesce(engine)
        engine.backend.writes.clear()
        return engine, engine.backend

    def _wait_for_writes(self, backend, value, deadline=3.0):
        end = time.monotonic() + deadline
        while time.monotonic() < end:
            if backend.writes_for(MAC1, value):
                return True
            time.sleep(0.02)
        return False

    def test_stop_is_deferred_until_the_minimum_pause_holds(self):
        engine, backend = self._engine_with(0.3)
        engine.on_stream_state('PAUSED')
        self.assertTrue(any(
            'stop deferred 0.3s (ASHA_CONTROL.STOP_MIN_PAUSE_SECONDS' in m
            for _lvl, m in engine.logger.records if isinstance(m, str)))
        # Not yet dispatched: no write shortly after the pause began, and
        # the deferral is visible in the introspection helper.
        time.sleep(0.1)
        self.assertEqual(backend.writes, [])
        self.assertIsNotNone(engine.pending_deferred_stop())
        # The pause holds: the Stop fires at the deadline.
        self.assertTrue(self._wait_for_writes(backend, '02', deadline=2.0),
                        'deferred Stop never fired')
        self.assertEqual(len(backend.writes_for(MAC1, '02')), 1)
        self.assertEqual(len(backend.writes_for(MAC2, '02')), 1)
        self.assertIsNone(engine.pending_deferred_stop())
        self.assertTrue(any(
            'dispatching deferred stop' in m
            for _lvl, m in engine.logger.records if isinstance(m, str)))

    def test_short_pause_never_sends_stop(self):
        engine, backend = self._engine_with(5.0)
        engine.on_stream_state('PAUSED')
        time.sleep(0.1)
        engine.on_stream_state('STREAMING')  # resumes inside the window
        self.assertTrue(any(
            'pause lasted' in m and 'stop not sent' in m
            for _lvl, m in engine.logger.records if isinstance(m, str)))
        quiesce(engine)
        self.assertEqual(backend.writes_for(MAC1, '02'), [])
        self.assertEqual(backend.writes_for(MAC2, '02'), [])
        self.assertIsNone(engine.pending_deferred_stop())
        # The resume is a real transition: Start dispatches normally.
        self.assertEqual(len(backend.writes_for(MAC1, '0101030001')), 1)
        # The state event records the suppressed stop as a no-command
        # observation.
        self.assertTrue(any(
            'stop not sent' in e.message for e in engine.published))

    def test_short_pause_discard_releases_the_stop_desire(self):
        # Field incident (2026-10-16 01:21 hardware log, minpause build):
        # the short-pause discard cleared the deferral but left the desired
        # 'stop' claim standing, so every later PAUSED of the session
        # coalesced as a duplicate of a stop that was never sent -- tracking
        # ran exactly once and a real minimum-holding pause never fired.
        # Start dispatch is disabled here (the field configuration): the
        # resume issues no Start, so only the discard itself can release
        # the claim.
        engine, backend = self._engine_with(0.3, start_dispatch_enabled=False)
        engine.on_stream_state('PAUSED')     # flap: pause arms the deferral
        time.sleep(0.05)
        engine.on_stream_state('STREAMING')  # resume inside the window
        quiesce(engine)
        self.assertEqual(backend.writes_for(MAC1, '02'), [])
        self.assertIsNone(engine.pending_deferred_stop())
        self.assertIsNone(engine.desired_action(),
                          'discarded deferred Stop left its desire standing')
        # The NEXT pause of the same session is decided on its own merits:
        # it re-arms and, held long enough, fires.
        engine.on_stream_state('PAUSED')
        self.assertIsNotNone(engine.pending_deferred_stop(),
                             'later pause did not re-arm: stop desire leaked')
        self.assertTrue(self._wait_for_writes(backend, '02', deadline=2.0),
                        'held pause never fired after a discarded flap')

    def test_resume_without_start_dispatch_releases_the_outstanding_stop_desire(self):
        # A dispatched Stop must not own the session: with Start dispatch
        # disabled the resume issues no Start, and an unreleased 'stop'
        # desire made the NEXT real pause of this session coalesce as a
        # duplicate -- at most one Stop per reader session, with further
        # stops only ever appearing after a session restart reset the engine
        # state (field follow-up to the 2026-10-16 01:26 generation-4 stop).
        engine, backend = self._engine_with(0.0, start_dispatch_enabled=False)
        engine.on_stream_state('PAUSED')     # real pause -> immediate Stop
        quiesce(engine)
        self.assertEqual(len(backend.writes_for(MAC1, '02')), 1)
        engine.on_stream_state('STREAMING')  # resume; Start dispatch disabled
        quiesce(engine)
        self.assertIsNone(engine.desired_action(),
                          'resume with Start dispatch disabled kept the stop desire')
        engine.on_stream_state('PAUSED')     # next real pause, same session
        quiesce(engine)
        self.assertEqual(len(backend.writes_for(MAC1, '02')), 2,
                         'second pause of the session never dispatched Stop')
        # The duplicate-suppression contract still holds inside one pause
        # interval: a repeated PAUSED report of the same state adds nothing.
        engine.on_stream_state('PAUSED')
        quiesce(engine)
        self.assertEqual(len(backend.writes_for(MAC1, '02')), 2)

    def test_repeated_paused_reports_do_not_rearm_the_deadline(self):
        engine, backend = self._engine_with(0.5)
        engine.on_stream_state('PAUSED')
        time.sleep(0.3)
        # A duplicate PAUSED (same pause interval) must not push the
        # deadline out: the remaining window is measured from the FIRST
        # report.  (A re-armed deadline would show ~0.5s remaining.)
        engine.on_stream_state('PAUSED')
        pending = engine.pending_deferred_stop()
        self.assertIsNotNone(pending)
        self.assertLess(pending[1], 0.35,
                        'duplicate PAUSED re-armed the deadline')
        self.assertTrue(self._wait_for_writes(backend, '02', deadline=1.5),
                        'Stop never fired after the original deadline')

    def test_session_boundary_and_shutdown_discard_a_pending_deferred_stop(self):
        engine, backend = self._engine_with(5.0)
        engine.on_stream_state('PAUSED')
        self.assertIsNotNone(engine.pending_deferred_stop())
        engine.on_reader_session_started()  # stream destroyed & recreated
        self.assertIsNone(engine.pending_deferred_stop())
        engine.on_stream_state('STREAMING')  # new session's baseline
        engine.on_stream_state('PAUSED')
        self.assertIsNotNone(engine.pending_deferred_stop())
        engine.begin_shutdown()
        self.assertIsNone(engine.pending_deferred_stop())
        quiesce(engine)
        self.assertEqual(backend.writes, [])


class TestVolumePolicyIndependence(unittest.TestCase):
    def test_stream_control_never_touches_the_volume_policy(self):
        engine, backend, _dm, _log = make_engine()
        try:
            engine.on_reader_session_started()
            # Consume the startup baseline: the session's FIRST reported
            # STREAMING dispatches nothing by design.
            engine.on_stream_state('STREAMING')
            quiesce(engine)
            engine.on_stream_state('PAUSED')
            quiesce(engine)
            engine.on_stream_state('STREAMING')
            quiesce(engine)
            # Every written value is an AudioControlPoint payload on the
            # control UUID: no volume characteristic value is ever sent here.
            for _mac, uuid, value in backend.writes:
                self.assertEqual(uuid, CONTROL_ID)
                self.assertIn(value, ('0101030001', '02'))
            # The engine asked policy_for('start'/'stop') only.  (A frozen
            # slots dataclass cannot be patched; spy through a wrapper.)
            asked = []
            inner = engine.retries

            class _Spy:
                @staticmethod
                def policy_for(operation):
                    asked.append(operation)
                    return inner.policy_for(operation)

            engine.retries = _Spy()
            engine.on_stream_state('PAUSED')
            quiesce(engine)
            self.assertTrue(asked)
            self.assertNotIn('volume', asked)
        finally:
            engine.shutdown()


class TestSessionBaselineAndDispatchGates(unittest.TestCase):
    """Session-baseline skip and the per-action dispatch gates.

    The sink's FIRST reported STREAMING of a reader session (its startup
    resume, typically right after the initial PAUSED report) is a
    stream-creation artifact: it issues no Start command, exactly like the
    GATT one-shot trigger's "first eligible STREAMING of this session" and
    the sink-restart feature's startup-resume grace.  Symmetrically, the
    initial PAUSED report (before any STREAMING was observed) is the sink's
    baseline advertisement and issues no Stop command.  ASHA_CONTROL
    .START_DISPATCH_ENABLED / .STOP_DISPATCH_ENABLED (defaults True) gate
    the two automatic commands independently.
    """

    def tearDown(self):
        engine = getattr(self, '_engine', None)
        if engine is not None:
            engine.shutdown()

    def test_first_streaming_of_session_issues_no_start_command(self):
        engine, backend, _dm, _log = make_engine()
        self._engine = engine
        engine.on_reader_session_started()
        engine.on_stream_state('STREAMING')  # the startup resume itself
        quiesce(engine)
        self.assertEqual(backend.writes, [])
        self.assertTrue(any(
            'first STREAMING of this reader session' in m
            for _lvl, m in engine.logger.records if isinstance(m, str)))
        # The state event reports the skip as a no-command observation.
        self.assertTrue(any(
            e.observed == 'STREAMING' and e.requested == '' and
            'startup baseline' in e.message for e in engine.published))
        # The observed layer still advanced; nothing is desired yet.
        self.assertEqual(engine.observed_state(), 'STREAMING')
        self.assertIsNone(engine.desired_action())

    def test_first_report_streaming_is_baseline_even_without_a_pause(self):
        # A session whose very first report is STREAMING (reader attached to
        # an already-running stream) is the same artifact: skipped.
        engine, backend, _dm, _log = make_engine()
        self._engine = engine
        engine.on_reader_session_started()
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        self.assertEqual(backend.writes, [])
        # A real pause and its resume dispatch normally afterwards.
        engine.on_stream_state('PAUSED')
        quiesce(engine)
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        self.assertEqual(len(backend.writes_for(MAC1, '02')), 1)
        self.assertEqual(len(backend.writes_for(MAC1, '0101030001')), 1)

    def test_baseline_skips_only_once_per_session(self):
        engine, backend, _dm, _log = make_engine()
        self._engine = engine
        engine.on_reader_session_started()
        engine.on_stream_state('STREAMING')   # skipped (baseline)
        quiesce(engine)
        engine.on_stream_state('PAUSED')      # Stop dispatches
        quiesce(engine)
        engine.on_stream_state('STREAMING')   # Start dispatches
        quiesce(engine)
        self.assertEqual(len(backend.writes_for(MAC1, '0101030001')), 1)
        self.assertEqual(len(backend.writes_for(MAC1, '02')), 1)
        # A new reader session re-arms the baseline: the fresh stream's
        # first reported STREAMING is skipped again.
        engine.on_reader_session_started()
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        self.assertEqual(len(backend.writes_for(MAC1, '0101030001')), 1)

    def test_start_dispatch_disabled_gate(self):
        engine, backend, _dm, _log = make_engine(
            settings_over={'start_dispatch_enabled': False})
        self._engine = engine
        engine.on_reader_session_started()
        engine.on_stream_state('STREAMING')   # baseline skip
        engine.on_stream_state('PAUSED')      # Stop still dispatches
        quiesce(engine)
        self.assertEqual(len(backend.writes_for(MAC1, '02')), 1)
        engine.on_stream_state('STREAMING')   # gated: no Start, ever
        quiesce(engine)
        self.assertEqual(backend.writes_for(MAC1, '0101030001'), [])
        self.assertTrue(any(
            'start dispatch disabled' in m
            for _lvl, m in engine.logger.records if isinstance(m, str)))
        self.assertTrue(any(
            e.observed == 'STREAMING' and e.requested == '' and
            'start dispatch disabled' in e.message for e in engine.published))

    def test_first_paused_before_any_streaming_issues_no_stop_command(self):
        # Field regression (2026-10-15 hardware log): the sink's initial
        # PAUSED report (unknown -> CONNECTING -> PAUSED, before any
        # STREAMING) dispatched a Stop whose write completed only after the
        # first STREAMING had already begun.  The session baseline swallows
        # it: no command is ever issued on a guess.
        engine, backend, _dm, _log = make_engine()
        self._engine = engine
        engine.on_reader_session_started()
        engine.on_stream_state('PAUSED')  # the sink's startup advertisement
        quiesce(engine)
        self.assertEqual(backend.writes, [])
        self.assertTrue(any(
            'new=PAUSED skipped: no STREAMING observed yet in this reader '
            'session' in m
            for _lvl, m in engine.logger.records if isinstance(m, str)))
        # The state event reports the skip as a no-command observation.
        self.assertTrue(any(
            e.observed == 'PAUSED' and e.requested == '' and
            'startup baseline' in e.message for e in engine.published))
        # No dispatch decision was made; the observed layer still advanced.
        self.assertIsNone(engine.desired_action())
        self.assertEqual(engine.observed_state(), 'PAUSED')
        self.assertFalse(any(
            'dispatching stop' in m
            for _lvl, m in engine.logger.records if isinstance(m, str)))

    def test_field_sequence_baseline_pause_streaming_then_real_cycle(self):
        # The full field sequence: baseline PAUSED (swallowed), first
        # STREAMING (swallowed), then real commands begin with the first
        # pause that follows an observed STREAMING -- the requested session
        # flow: skip the first, act on the real pause, and the resume after
        # it is where the sink-restart feature triggers.
        engine, backend, _dm, _log = make_engine()
        self._engine = engine
        engine.on_reader_session_started()
        engine.on_stream_state('PAUSED')      # startup advertisement
        quiesce(engine)
        engine.on_stream_state('STREAMING')   # startup resume
        quiesce(engine)
        self.assertEqual(backend.writes, [])
        engine.on_stream_state('PAUSED')      # the user's first real pause
        quiesce(engine)
        self.assertEqual(len(backend.writes_for(MAC1, '02')), 1)
        self.assertEqual(len(backend.writes_for(MAC2, '02')), 1)
        # The dispatch is a real pause: the reported previous state is the
        # observed STREAMING, not the swallowed baseline.
        self.assertTrue(any(
            'observed PAUSED (was STREAMING); dispatching stop' in m
            for _lvl, m in engine.logger.records if isinstance(m, str)))
        engine.on_stream_state('STREAMING')   # the real resume
        quiesce(engine)
        self.assertEqual(len(backend.writes_for(MAC1, '0101030001')), 1)

    def test_stop_dispatch_disabled_gate(self):
        engine, backend, _dm, _log = make_engine(
            settings_over={'stop_dispatch_enabled': False})
        self._engine = engine
        engine.on_reader_session_started()
        # The raw first PAUSED is skipped by the session baseline (the
        # baseline gate precedes the config gate): still no command.
        engine.on_stream_state('PAUSED')
        quiesce(engine)
        self.assertEqual(backend.writes_for(MAC1, '02'), [])
        self.assertTrue(any(
            'no STREAMING observed yet in this reader session' in m
            for _lvl, m in engine.logger.records if isinstance(m, str)))
        engine.on_stream_state('STREAMING')   # baseline skip
        engine.on_stream_state('PAUSED')      # gated: no Stop, ever
        quiesce(engine)
        self.assertEqual(backend.writes_for(MAC1, '02'), [])
        self.assertTrue(any(
            'stop dispatch disabled' in m
            for _lvl, m in engine.logger.records if isinstance(m, str)))
        engine.on_stream_state('STREAMING')   # Start dispatches normally
        quiesce(engine)
        self.assertEqual(len(backend.writes_for(MAC1, '0101030001')), 1)

    def test_gates_respect_the_master_switch_ordering(self):
        # With the master switch off, the per-action gates are irrelevant:
        # the disabled branch runs first and nothing is dispatched either way.
        engine, backend, _dm, _log = make_engine(settings_over={
            'enabled': False, 'start_dispatch_enabled': False})
        self._engine = engine
        engine.on_reader_session_started()
        engine.on_stream_state('STREAMING')
        engine.on_stream_state('PAUSED')
        quiesce(engine)
        self.assertEqual(backend.writes, [])
        self.assertTrue(any(
            'automatic control disabled' in m
            for _lvl, m in engine.logger.records if isinstance(m, str)))

class _PoolThenDbusChainBackend:
    """Stand-in for the REAL DBusBackend.write_characteristic contract
    (backend/dbus.py:2036-2057): ONE logical write, TWO transports -- the
    bluetoothctl pool leg fails after pool_delay seconds, the D-Bus
    fallback leg then succeeds.  Used to pin the outcome accounting: the
    engine records ONE GATT-OUTCOME per attempt whose elapsed covers BOTH
    transports, and the retry counter never sees the internal fallback
    (repetition=1 was the field's INITIAL attempt, not a retry)."""

    def __init__(self, pool_delay=0.15):
        self.writes = []
        self.pool_legs = 0
        self.pool_delay = pool_delay
        self.lock = threading.Lock()

    def write_characteristic(self, mac, uuid, value, timeout=None):
        with self.lock:
            self.writes.append((mac, uuid, value))
        time.sleep(self.pool_delay)      # pool leg: consumes its window, fails
        with self.lock:
            self.pool_legs += 1
        return True                      # D-Bus fallback leg succeeds


class TestPauseEpisodeLifecycle(unittest.TestCase):
    """Every pause episode decided on its own merits, and the write path's
    logical-operation accounting (field work order 2026-10-16):

    * two independent minimum-holding pauses dispatch exactly one Stop each;
    * a short pause after a long one leaves no stale Stop;
    * a resume racing the deadline produces at most ONE Stop write, then the
      Start converges (an in-flight write cannot be recalled);
    * shutdown during a blocked write cancels without a further attempt;
    * a pool failure plus D-Bus fallback is ONE logical write whose single
      outcome line's elapsed covers both transports.
    """

    def _make(self, backend=None, **over):
        over.setdefault('stop_min_pause_seconds', 0.05)
        devices = over.pop('devices', [(MAC1, 'Left', 'primary')])
        engine, backend_, dm, logger = make_engine(
            devices=devices, settings_over=over, backend=backend)
        self.addCleanup(engine.shutdown)
        return engine, backend_, logger

    def _wait_no_pending(self, engine, deadline=3.0):
        end = time.monotonic() + deadline
        while time.monotonic() < end:
            if engine.pending_deferred_stop() is None:
                return True
            time.sleep(0.01)
        return engine.pending_deferred_stop() is None

    def _wait_first_write(self, backend, deadline=3.0):
        end = time.monotonic() + deadline
        while time.monotonic() < end:
            with backend.lock:
                if backend.writes:
                    return True
            time.sleep(0.01)
        return False

    def test_two_independent_long_pauses_dispatch_one_stop_each(self):
        engine, backend, logger = self._make()
        engine.on_stream_state('STREAMING')          # startup baseline
        quiesce(engine)
        self.assertEqual(backend.writes, [])
        engine.on_stream_state('PAUSED')             # episode 1
        self.assertTrue(self._wait_no_pending(engine))
        quiesce(engine)
        self.assertEqual(len(backend.writes_for(MAC1, engine._payload_hex('stop'))), 1)
        engine.on_stream_state('STREAMING')          # resume -> Start
        quiesce(engine)
        engine.on_stream_state('PAUSED')             # episode 2: own timer
        self.assertTrue(self._wait_no_pending(engine))
        quiesce(engine)
        self.assertEqual(len(backend.writes_for(MAC1, engine._payload_hex('stop'))), 2)
        gens = [e.generation for e in engine.published
                if e.requested == 'stop' and e.outcome == 'confirmed']
        self.assertEqual(len(gens), 2)
        self.assertEqual(len(set(gens)), 2)

    def test_two_independent_long_pauses_with_start_dispatch_disabled(self):
        """The field wedge path (2026-10-16 01:21 hardware log, fixed by
        120e19f): a dispatched Stop + a resume with Start dispatch disabled
        must release the outstanding 'stop' desire at the resume -- keeping
        it made every later PAUSED of the session coalesce as a duplicate
        ('already desired, no duplicate command'), so pause tracking ran
        exactly once and a real minimum-holding pause never dispatched."""
        engine, backend, logger = self._make(start_dispatch_enabled=False)
        engine.on_stream_state('STREAMING')          # startup baseline
        quiesce(engine)
        engine.on_stream_state('PAUSED')             # episode 1 -> Stop
        self.assertTrue(self._wait_no_pending(engine))
        quiesce(engine)
        stop_hex = engine._payload_hex('stop')
        self.assertEqual(len(backend.writes_for(MAC1, stop_hex)), 1)
        engine.on_stream_state('STREAMING')          # resume: no Start dispatch
        quiesce(engine)
        engine.on_stream_state('PAUSED')             # episode 2: MUST arm
        self.assertTrue(self._wait_no_pending(engine))
        quiesce(engine)
        self.assertEqual(len(backend.writes_for(MAC1, stop_hex)), 2)

    def test_short_pause_after_a_long_pause_leaves_no_stale_stop(self):
        engine, backend, logger = self._make()
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        engine.on_stream_state('PAUSED')             # long pause -> Stop
        self.assertTrue(self._wait_no_pending(engine))
        quiesce(engine)
        engine.on_stream_state('STREAMING')          # resume -> Start
        quiesce(engine)
        stop_hex = engine._payload_hex('stop')
        self.assertEqual(len(backend.writes_for(MAC1, stop_hex)), 1)
        engine.on_stream_state('PAUSED')             # short pause: discarded
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        self.assertEqual(len(backend.writes_for(MAC1, stop_hex)), 1)
        self.assertTrue(any(
            'pause lasted' in m and 'stop not sent' in m
            for _lvl, m in logger.records if isinstance(m, str)))

    def test_resume_racing_the_deadline_yields_one_stop_then_converges(self):
        hang = threading.Event()
        backend = FakeBackend(hang=hang)
        engine, backend, logger = self._make(backend=backend)
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        engine.on_stream_state('PAUSED')             # deferral arms (0.05s)
        self.assertTrue(self._wait_first_write(backend))   # write IN FLIGHT
        engine.on_stream_state('STREAMING')          # resume races the write
        hang.set()
        quiesce(engine)
        # Exactly one Stop write for the episode; the Start converges after
        # the un-recallable in-flight write completes.  The expected Start
        # hex derives with the device mac (auto otherstate byte).
        start_hex = engine._payload_hex('start', MAC1)
        self.assertEqual(len(backend.writes_for(MAC1, engine._payload_hex('stop'))), 1)
        self.assertEqual(len(backend.writes_for(MAC1, start_hex)), 1)
        time.sleep(0.1)
        quiesce(engine)
        self.assertEqual(len(backend.writes_for(MAC1, engine._payload_hex('stop'))), 1)

    def test_shutdown_during_a_blocked_write_cancels_without_further_attempts(self):
        hang = threading.Event()
        backend = FakeBackend(fail_macs={MAC1}, hang=hang)
        engine, backend, logger = self._make(
            backend=backend, stop_min_pause_seconds=0.0)
        engine.on_stream_state('STREAMING')          # baseline
        quiesce(engine)
        engine.on_stream_state('PAUSED')             # immediate dispatch
        self.assertTrue(self._wait_first_write(backend))
        engine.begin_shutdown()                      # cancel DURING the write
        hang.set()
        quiesce(engine)
        # Attempt 1 failed (backend False); the retry loop must observe the
        # shutdown cancellation BEFORE scheduling attempt 2.
        self.assertEqual(len(backend.writes), 1)
        self.assertTrue(any(
            'cancelled after 1 attempt(s)' in m
            for _lvl, m in logger.records if isinstance(m, str)))

    def test_pool_failure_fallback_is_one_logical_write_covering_both_transports(self):
        backend = _PoolThenDbusChainBackend(pool_delay=0.15)
        engine, backend, logger = self._make(
            backend=backend, stop_min_pause_seconds=0.0)
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        engine.on_stream_state('PAUSED')
        quiesce(engine)
        # ONE logical write (one write_characteristic call), ONE outcome
        # line, initial-attempt repetition=1, elapsed covering BOTH legs.
        self.assertEqual(len(backend.writes), 1)
        self.assertEqual(backend.pool_legs, 1)
        gatt_lines = [m for lvl, m in logger.records
                      if lvl == 'gatt' and isinstance(m, str)]
        self.assertEqual(len(gatt_lines), 1)
        line = gatt_lines[0]
        self.assertIn('outcome=BACKEND_CONFIRMED', line)
        self.assertIn('repetition=1', line)
        elapsed = float(line.split('elapsed=')[1].split()[0])
        self.assertGreaterEqual(elapsed, 0.14)
        self.assertTrue(any(
            'stop written' in m and '(attempt 1)' in m
            for _lvl, m in logger.records if isinstance(m, str)))
        self.assertTrue(any(
            'confirmed after 1 attempt(s)' in m
            for _lvl, m in logger.records if isinstance(m, str)))


class TestStopFlagRearmPolicy(unittest.TestCase):
    """ASHA_CONTROL.STOP_FLAG_REARM: the stop flag's (the outstanding 'stop'
    desire plus its deferred minimum-pause window arm) configurable lifecycle.

    * scope is ALWAYS per connection session: a reader-session boundary or
      shutdown resets the flag;
    * 'per-pause-episode' (the default) re-arms the flag every time a pause
      enters the STOP_MIN_PAUSE_SECONDS window -- every qualifying pause of
      the session may dispatch its own Stop;
    * 'once-per-session' arms it at most once per connection session (the
      legacy rollback mode): the first window entry -- fired or discarded --
      consumes it, later pauses of the same session do not re-arm;
    * repeated PAUSED reports of the same pause never consume the flag twice;
    * STOP_MIN_PAUSE_SECONDS == 0.0 never arms or consults the flag.
    """

    def _make(self, mode, **over):
        over.setdefault('stop_min_pause_seconds', 0.05)
        over['stop_flag_rearm'] = mode
        engine, backend_, dm, logger = make_engine(
            devices=[(MAC1, 'Left', 'primary')], settings_over=over)
        self.addCleanup(engine.shutdown)
        return engine, backend_, logger

    def _wait_no_pending(self, engine, deadline=3.0):
        end = time.monotonic() + deadline
        while time.monotonic() < end:
            if engine.pending_deferred_stop() is None:
                return True
            time.sleep(0.01)
        return engine.pending_deferred_stop() is None

    def test_default_mode_rearms_for_every_window_entry(self):
        """'per-pause-episode' (the registered default, set explicitly here):
        each qualifying pause of the connection session arms the flag afresh
        and dispatches its own Stop."""
        engine, backend, logger = self._make('per-pause-episode')
        engine.on_stream_state('STREAMING')          # startup baseline
        quiesce(engine)
        self.assertFalse(engine.stop_flag_used())
        stop_hex = engine._payload_hex('stop')
        engine.on_stream_state('PAUSED')             # episode 1 consumes the flag
        self.assertTrue(self._wait_no_pending(engine))
        quiesce(engine)
        self.assertTrue(engine.stop_flag_used())
        self.assertEqual(len(backend.writes_for(MAC1, stop_hex)), 1)
        engine.on_stream_state('STREAMING')          # resume -> Start
        quiesce(engine)
        engine.on_stream_state('PAUSED')             # episode 2 RE-ARMS the flag
        self.assertTrue(self._wait_no_pending(engine))
        quiesce(engine)
        self.assertTrue(engine.stop_flag_used())
        self.assertEqual(len(backend.writes_for(MAC1, stop_hex)), 2)

    def test_once_per_session_arms_only_the_first_episode(self):
        """'once-per-session': the first fired episode consumes the flag; the
        next pause of the same connection session does not re-arm it (no
        deferral, no write), with the currently desired Start left standing."""
        engine, backend, logger = self._make('once-per-session')
        engine.on_stream_state('STREAMING')          # startup baseline
        quiesce(engine)
        stop_hex = engine._payload_hex('stop')
        start_hex = engine._payload_hex('start', MAC1)
        engine.on_stream_state('PAUSED')             # episode 1 -> Stop, flag used
        self.assertTrue(self._wait_no_pending(engine))
        quiesce(engine)
        self.assertTrue(engine.stop_flag_used())
        self.assertEqual(len(backend.writes_for(MAC1, stop_hex)), 1)
        engine.on_stream_state('STREAMING')          # resume -> Start dispatch
        quiesce(engine)
        self.assertEqual(len(backend.writes_for(MAC1, start_hex)), 1)
        engine.on_stream_state('PAUSED')             # episode 2: NOT re-armed
        quiesce(engine)
        self.assertIsNone(engine.pending_deferred_stop())
        self.assertTrue(engine.stop_flag_used())
        self.assertEqual(len(backend.writes_for(MAC1, stop_hex)), 1)
        self.assertTrue(any(
            'stop flag already used this connection session' in m
            and 'not re-arming' in m
            for _lvl, m in logger.records if isinstance(m, str)))
        self.assertTrue(any(
            getattr(e, 'message', '') and 'not re-arming' in e.message
            for e in engine.published))

    def test_once_per_session_short_pause_consumes_the_flag(self):
        """'once-per-session': a discarded short pause consumes the flag too,
        so the later real minimum-holding pause of the same session does not
        dispatch (the documented legacy rollback semantics)."""
        engine, backend, logger = self._make('once-per-session')
        engine.on_stream_state('STREAMING')          # startup baseline
        quiesce(engine)
        engine.on_stream_state('PAUSED')             # episode 1: short
        engine.on_stream_state('STREAMING')          # resume inside the window
        quiesce(engine)
        self.assertIsNone(engine.pending_deferred_stop())
        self.assertTrue(engine.stop_flag_used())
        self.assertTrue(any(
            'pause lasted' in m and 'stop not sent' in m
            for _lvl, m in logger.records if isinstance(m, str)))
        engine.on_stream_state('PAUSED')             # episode 2: NOT re-armed
        quiesce(engine)
        self.assertIsNone(engine.pending_deferred_stop())
        time.sleep(0.08)
        quiesce(engine)
        self.assertEqual(backend.writes_for(MAC1, engine._payload_hex('stop')), [])
        self.assertTrue(any(
            'stop flag already used this connection session' in m
            for _lvl, m in logger.records if isinstance(m, str)))

    def test_once_per_session_resets_at_reader_session_boundary(self):
        """The flag's scope is per connection session in BOTH modes: a new
        reader session re-arms a consumed flag."""
        engine, backend, logger = self._make('once-per-session')
        engine.on_stream_state('STREAMING')          # session 1 baseline
        quiesce(engine)
        engine.on_stream_state('PAUSED')             # episode 1 -> Stop
        self.assertTrue(self._wait_no_pending(engine))
        quiesce(engine)
        self.assertTrue(engine.stop_flag_used())
        engine.on_reader_session_started()           # new connection session
        self.assertFalse(engine.stop_flag_used())
        engine.on_stream_state('STREAMING')          # session 2 baseline
        quiesce(engine)
        engine.on_stream_state('PAUSED')             # arms again in session 2
        self.assertTrue(self._wait_no_pending(engine))
        quiesce(engine)
        self.assertTrue(engine.stop_flag_used())
        self.assertEqual(len(backend.writes_for(MAC1, engine._payload_hex('stop'))), 2)

    def test_repeated_paused_reports_consume_the_flag_once(self):
        """Repeated PAUSED reports of the same pause return at the duplicate
        check: one flag consumption, one deadline, one Stop."""
        engine, backend, logger = self._make('per-pause-episode')
        engine.on_stream_state('STREAMING')          # startup baseline
        quiesce(engine)
        engine.on_stream_state('PAUSED')             # arms the window
        engine.on_stream_state('PAUSED')             # duplicate: no re-arm
        engine.on_stream_state('PAUSED')             # duplicate: no re-arm
        self.assertTrue(self._wait_no_pending(engine))
        quiesce(engine)
        self.assertTrue(engine.stop_flag_used())
        self.assertEqual(len(backend.writes_for(MAC1, engine._payload_hex('stop'))), 1)

    def test_zero_window_never_arms_or_consults_the_flag(self):
        """STOP_MIN_PAUSE_SECONDS == 0.0 dispatches immediately: no window
        entry, no flag consumption, in either mode."""
        for mode in ('per-pause-episode', 'once-per-session'):
            with self.subTest(mode=mode):
                engine, backend, logger = self._make(mode, stop_min_pause_seconds=0.0)
                engine.on_stream_state('STREAMING')      # startup baseline
                quiesce(engine)
                engine.on_stream_state('PAUSED')         # immediate dispatch
                quiesce(engine)
                engine.on_stream_state('STREAMING')
                quiesce(engine)
                engine.on_stream_state('PAUSED')
                quiesce(engine)
                self.assertFalse(engine.stop_flag_used())
                self.assertEqual(
                    len(backend.writes_for(MAC1, engine._payload_hex('stop'))), 2)


class TestReattemptInvalidationOnNewConnection(unittest.TestCase):
    """Field direction (2026-10-16): invalidate the reattempts on new asha.

    A new ASHA device connection ends every outstanding reattempt (an
    additional attempt still scheduled by an in-flight command's retry
    loop): each such loop ends 'cancelled' with no further write.  First
    attempts are not reattempts (an in-flight write cannot be recalled),
    loops that START after the new connection keep their policy, and the
    desired state / deferred-Stop / stop-flag lifecycles are untouched.
    """

    def test_new_connection_invalidates_pending_reattempts(self):
        backend = FakeBackend(fail_macs={MAC1})
        engine, backend, dm, logger = make_engine(backend=backend)
        engine.on_reader_session_started()
        # Consume the startup baseline, then isolate the window under test.
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        engine.on_stream_state('PAUSED')
        quiesce(engine)
        backend.writes.clear()
        backend.hang = threading.Event()
        original_write = backend.write_characteristic

        def write(mac, uuid, value, timeout=None):
            # MAC1 parks inside its FIRST attempt; MAC2 completes at once.
            if mac == MAC2:
                return original_write(mac, uuid, value, timeout)
            backend.hang.wait(2.0)
            return original_write(mac, uuid, value, timeout)

        backend.write_characteristic = write
        engine.on_stream_state('STREAMING')      # Start dispatch; MAC1 parks
        time.sleep(0.1)
        engine.on_device_connected(MAC2)         # the new ASHA lands mid-loop
        backend.hang.set()
        quiesce(engine, deadline=3.0)
        engine.shutdown()
        # The parked first attempt completed; the reattempts never fired.
        self.assertEqual(len(backend.writes_for(MAC1, '0101030001')), 1)
        # MAC2's own first attempt (not a reattempt) still ran exactly once.
        self.assertEqual(len(backend.writes_for(MAC2)), 1)
        # MAC1's loop is reported honestly as cancelled.
        self.assertTrue(any(
            e.mac == MAC1 and e.outcome == 'cancelled' and e.requested == 'start'
            for e in engine.published))
        self.assertTrue(any(
            'invalidated' in m and 'new ASHA' in m
            for _lvl, m in logger.records if isinstance(m, str)))

    def test_invalidation_composes_with_enabled_retrigger(self):
        backend = FakeBackend(fail_macs={MAC1})
        engine, backend, dm, logger = make_engine(
            backend=backend, settings_over={'retrigger_after_reconnect': True})
        engine.on_reader_session_started()
        engine.on_stream_state('STREAMING')
        quiesce(engine)
        engine.on_stream_state('PAUSED')
        quiesce(engine)
        backend.writes.clear()
        backend.hang = threading.Event()
        original_write = backend.write_characteristic

        def write(mac, uuid, value, timeout=None):
            if mac == MAC2:
                return original_write(mac, uuid, value, timeout)
            backend.hang.wait(2.0)
            return original_write(mac, uuid, value, timeout)

        backend.write_characteristic = write
        engine.on_stream_state('STREAMING')      # Start dispatch; MAC1 parks
        time.sleep(0.1)
        engine.on_device_connected(MAC2)         # invalidation + retrigger
        backend.hang.set()
        quiesce(engine, deadline=3.0)
        engine.shutdown()
        # The pre-connection loop was invalidated (no MAC1 reattempt) and the
        # retrigger Start was issued for the reconnected device only.
        self.assertEqual(len(backend.writes_for(MAC1, '0101030001')), 1)
        self.assertEqual(len(backend.writes_for(MAC2)), 1)
        self.assertTrue(any(
            'invalidated' in m and 'new ASHA' in m
            for _lvl, m in logger.records if isinstance(m, str)))
        self.assertTrue(any(
            're-issuing Start' in m and 'RETRIGGER_AFTER_RECONNECT' in m
            for _lvl, m in logger.records if isinstance(m, str)))

    def test_reattempt_waiting_in_its_delay_is_interrupted_immediately(self):
        backend = FakeBackend(fail_macs={MAC1})
        engine, backend, dm, logger = make_engine(
            backend=backend,
            retry_over={'stop': dict(enabled=True, max_retries=5, unlimited=False,
                                     delay_s=1.0, on_uncertain='never')})
        engine.on_reader_session_started()
        engine.on_stream_state('STREAMING')      # startup baseline
        quiesce(engine)
        engine.on_stream_state('PAUSED')         # Stop dispatch; MAC1 fails
        deadline = time.monotonic() + 2.0        # wait for the first attempt
        while time.monotonic() < deadline and len(backend.writes_for(MAC1, '02')) < 1:
            time.sleep(0.01)
        self.assertEqual(len(backend.writes_for(MAC1, '02')), 1)
        time.sleep(0.05)                         # let the loop enter its delay
        t0 = time.monotonic()
        engine.on_device_connected(MAC2)         # interrupts the delay wait
        quiesce(engine, deadline=3.0)
        elapsed = time.monotonic() - t0
        engine.shutdown()
        # The wait returned at once; the reattempt never fired.
        self.assertLess(elapsed, 0.5)
        self.assertEqual(len(backend.writes_for(MAC1, '02')), 1)

    def test_new_connection_preserves_desired_state_and_deferred_stop(self):
        engine, backend, dm, logger = make_engine(
            settings_over={'stop_min_pause_seconds': 0.3})
        engine.on_reader_session_started()
        engine.on_stream_state('STREAMING')      # startup baseline: no command
        quiesce(engine)
        engine.on_stream_state('PAUSED')         # arms the deferred Stop
        self.assertIsNotNone(engine.pending_deferred_stop())
        self.assertTrue(engine.stop_flag_used())
        engine.on_device_connected(MAC2)         # new ASHA inside the window
        # The pause-episode policy is NOT touched by the invalidation.
        self.assertIsNotNone(engine.pending_deferred_stop())
        self.assertTrue(engine.stop_flag_used())
        self.assertEqual(engine.desired_action(), 'stop')
        time.sleep(0.4)                          # the pause holds past the window
        quiesce(engine, deadline=3.0)
        engine.shutdown()
        # The deferred Stop still fired exactly once per device.
        self.assertEqual(len(backend.writes_for(MAC1, '02')), 1)
        self.assertEqual(len(backend.writes_for(MAC2, '02')), 1)

    def test_commands_dispatched_after_the_new_connection_keep_their_policy(self):
        class _FailOncePerValue(FakeBackend):
            """Fails MAC1's FIRST write of each distinct payload value."""

            def __init__(self):
                super().__init__()
                self._failed = set()

            def write_characteristic(self, mac, uuid, value, timeout=None):
                if mac == MAC1 and value not in self._failed:
                    with self.lock:
                        self._failed.add(value)
                        self.writes.append((mac, uuid, value))
                    return False
                return super().write_characteristic(mac, uuid, value, timeout)

        backend = _FailOncePerValue()
        engine, backend, dm, logger = make_engine(backend=backend)
        engine.on_reader_session_started()
        engine.on_device_connected(MAC2)         # new ASHA BEFORE any dispatch
        engine.on_stream_state('STREAMING')      # startup baseline: no command
        quiesce(engine)
        engine.on_stream_state('PAUSED')         # Stop: fail once, then retry
        quiesce(engine, deadline=3.0)
        engine.on_stream_state('STREAMING')      # Start: fail once, then retry
        quiesce(engine, deadline=3.0)
        engine.shutdown()
        # Both post-connection dispatches ran their FULL retry policy
        # (initial + one retry) -- the epoch only kills pre-connection loops.
        self.assertEqual(len(backend.writes_for(MAC1, '02')), 2)
        self.assertEqual(len(backend.writes_for(MAC1, '0101030001')), 2)


if __name__ == '__main__':
    unittest.main()
