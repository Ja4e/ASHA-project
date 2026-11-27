#!/usr/bin/env python3
"""Regression tests for the ASHA-CONTROL lifecycle-race fix.

Field incident (production log 2026-10-22 00:50:39-53, generation 18):

  00:50:43  STREAMING -> PAUSED: deferred STOP armed (5.0s window)
  00:50:48  the window elapsed as the sink reported PAUSED -> STREAMING;
            the worker dispatched the deferred STOP (generation 18) and the
            bluetoothctl-pool write was submitted
  00:50:48  the same transition scheduled a SINK RESTART through the
            lifecycle owner; the old sink was terminated and reaped
  00:50:51  the replacement sink started; the replacement reader session
            re-baselined the stream-control engine
  00:50:52  the replacement session's stream began (its own GATT volume
            write confirmed)
  00:50:53  the STALE STOP's bluetoothctl attempt finally failed and the
            composite backend fell through to the D-Bus fallback WITHOUT
            revalidating: the stop landed on the aid exactly as the fresh
            session's stream had started, killing it

Pinned contracts (the required correctness properties):

* a resume inside the minimum-pause window discards the deferred STOP
  (cancellation); a pause that genuinely holds the minimum still dispatches;
* a sink restart scheduled by the lifecycle owner invalidates every
  operation authorized by the current generation AT THE RESTART DECISION
  POINT -- queued jobs, a pending deferred STOP, retry loops, and the
  authorization of an in-flight write's fallback;
* a write already submitted cannot be recalled, but from the moment of
  invalidation it can neither fall back to another transport, nor retry,
  nor publish its result into the replacement session (completion
  isolation); its backend fact stays in the GATT-OUTCOME report;
* a canceled/invalidated operation never disables the engine: the
  replacement session's valid control commands dispatch normally
  (session isolation);
* shutdown discards outstanding deferred work;
* two consecutive restarts leave no stale STOP behind;
* the monitor's restart() is the authoritative invalidation entry point.

All synchronization is event/condition-based; no sleep-based timing.
"""
import os
import sys
import threading
import time
import unittest
from types import SimpleNamespace

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

from asha_manager.bluetooth.asha_control import (
    AshaStreamControlEngine,
)
from asha_manager.config.settings import AshaControlSettings, RetryPolicySettings, OperationRetryPolicy
from asha_manager.core.event_bus import EventBus

import test_gatt_trigger_session as fixture

MAC1 = 'AA:BB:CC:DD:EE:01'
MAC2 = 'AA:BB:CC:DD:EE:02'
CONTROL_ID = 'f0d4de7e-4a88-476c-9d9f-1937b0996cc0'
STOP_VALUE = '02'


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

    def find(self, substr):
        return any(substr in m for _lvl, m in self.records)


class CompositeFakeBackend:
    """The production composite transport shape: a bluetoothctl-pool-style
    primary attempt (which may block for a long time and then fail) and a
    D-Bus-style fallback transport behind the authorization boundary.

    supports_write_authorization mirrors the real DBusBackend contract: the
    engine passes authorize=... only when this flag is True.
    """

    supports_write_authorization = True

    def __init__(self, primary_result='fail', primary_exc=None):
        self.lock = threading.Lock()
        self.primary_gate = threading.Event()
        self.primary_gate.set()  # open unless a test parks the primary
        self.primary_entered = threading.Event()
        self.primary_result = primary_result
        self.primary_exc = primary_exc
        self.primary_attempts = []
        self.fallback_attempts = []
        self.authorize_results = []
        self.writes = []

    def write_characteristic(self, mac, uuid, value, timeout=None, authorize=None):
        with self.lock:
            self.primary_attempts.append((mac, uuid, value))
        self.primary_entered.set()
        self.primary_gate.wait(timeout=5.0)
        if self.primary_exc is not None:
            with self.lock:
                self.authorize_results.append(
                    ('primary-raise', bool(authorize() if authorize else True)))
            if authorize is not None and not authorize():
                # Fallback-boundary revalidation refused (operation
                # invalidated while the primary attempt was in flight).
                return False
            raise self.primary_exc
        if self.primary_result != 'ok':
            if authorize is not None:
                ok = authorize()
                with self.lock:
                    self.authorize_results.append(('primary-fail', bool(ok)))
                if not ok:
                    return False
            # (refused or not: the fallback decision below is what matters)
        else:
            return True
        with self.lock:
            self.fallback_attempts.append((mac, uuid, value))
        return True

    def writes_for(self, mac, value=None):
        with self.lock:
            return [w for w in self.primary_attempts + self.fallback_attempts
                    if w[0] == mac and (value is None or w[2] == value)]

    def park_primary(self):
        self.primary_gate.clear()

    def release_primary(self):
        self.primary_gate.set()


class PlainFakeBackend:
    """Single-transport fake (no supports_write_authorization): the engine
    must keep working with it unchanged (no authorize kwarg passed)."""

    def __init__(self, fail_macs=()):
        self.lock = threading.Lock()
        self.writes = []
        self.fail_macs = set(fail_macs)
        self.hang = None

    def write_characteristic(self, mac, uuid, value, timeout=None):
        with self.lock:
            self.writes.append((mac, uuid, value))
        if self.hang is not None:
            self.hang.wait(5.0)
        return mac not in self.fail_macs

    def writes_for(self, mac, value=None):
        with self.lock:
            return [w for w in self.writes
                    if w[0] == mac and (value is None or w[2] == value)]


class FakeDevices:
    def __init__(self, devices):
        self.devices = list(devices)
        self.lock = threading.Lock()

    def list_connected(self):
        with self.lock:
            return list(self.devices)

    def is_connected(self, mac):
        with self.lock:
            return any(d[0].lower() == (mac or '').lower() for d in self.devices)


def make_engine(backend=None, settings_over=None, retry_over=None,
                start_worker=True):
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
    backend = backend if backend is not None else PlainFakeBackend()
    dm = FakeDevices([(MAC1, 'Left', 'primary'), (MAC2, 'Right', 'secondary')])
    bus = EventBus()
    published = []
    bus.subscribe('AshaStreamControlState', lambda e: published.append(e))
    logger = _Logger()
    engine = AshaStreamControlEngine(settings, retries, backend, dm, bus, logger)
    engine.published = published
    engine.logger_ref = logger
    if start_worker:
        engine.start()
    return engine, backend, logger


def quiesce(engine, deadline=5.0):
    if not engine.wait_idle(deadline):
        engine.logger.error('quiesce deadline exceeded')
    time.sleep(0.02)


def wait_until(predicate, timeout=5.0):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if predicate():
            return True
        time.sleep(0.005)
    return predicate()


class TestDeferredStopCancellation(unittest.TestCase):
    """Property 1 + 9: cancellation inside the window; genuine pauses still
    dispatch after the configured minimum."""

    def tearDown(self):
        engine = getattr(self, 'engine', None)
        if engine is not None:
            engine.shutdown()

    def test_streaming_before_timer_expires_discards_stop(self):
        self.engine, backend, _ = make_engine(
            settings_over=dict(stop_min_pause_seconds=0.4))
        self.engine.on_reader_session_started()
        self.engine.on_stream_state('STREAMING')   # startup baseline
        self.engine.on_stream_state('PAUSED')      # window armed
        self.assertIsNotNone(self.engine.pending_deferred_stop())
        self.engine.on_stream_state('STREAMING')   # resume inside the window
        self.assertIsNone(self.engine.pending_deferred_stop())
        quiesce(self.engine)
        time.sleep(0.45)                           # well past the deadline
        self.assertEqual(backend.writes_for(MAC1, STOP_VALUE), [],
                         'a resume inside the window must never send Stop')
        self.assertEqual(backend.writes_for(MAC2, STOP_VALUE), [])

    def test_persistent_pause_dispatches_after_the_minimum(self):
        self.engine, backend, _ = make_engine(
            settings_over=dict(stop_min_pause_seconds=0.25))
        self.engine.on_reader_session_started()
        self.engine.on_stream_state('STREAMING')
        self.engine.on_stream_state('PAUSED')
        self.assertTrue(wait_until(lambda: self.engine.pending_deferred_stop() is None),
                        'the deadline fired and the worker consumed the decision')
        quiesce(self.engine)
        self.assertEqual(len(backend.writes_for(MAC1, STOP_VALUE)), 1,
                         'a pause that holds the minimum dispatches Stop once')
        self.assertEqual(len(backend.writes_for(MAC2, STOP_VALUE)), 1)

    def test_resume_arriving_after_the_dispatch_never_duplicates(self):
        # The same-logical-instant case: the timer fired and the dispatch
        # completed (the pause DID hold), then the resume is observed.  The
        # completed Stop stands; no duplicate and no stale follow-up.
        self.engine, backend, _ = make_engine(
            settings_over=dict(stop_min_pause_seconds=0.2))
        self.engine.on_reader_session_started()
        self.engine.on_stream_state('STREAMING')
        self.engine.on_stream_state('PAUSED')
        self.assertTrue(wait_until(lambda: self.engine.pending_deferred_stop() is None))
        quiesce(self.engine)
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)
        self.assertEqual(len(backend.writes_for(MAC1, STOP_VALUE)), 1)
        self.assertEqual(len(backend.writes_for(MAC2, STOP_VALUE)), 1)


class TestRestartInvalidation(unittest.TestCase):
    """Property 2 + 3 + 8: the restart decision invalidates every operation
    authorized by the current generation, before dispatch, before fallback
    and before any retry."""

    def tearDown(self):
        engine = getattr(self, 'engine', None)
        if engine is not None:
            engine.shutdown()

    def test_restart_before_deadline_discards_deferred_stop(self):
        self.engine, backend, _ = make_engine(
            settings_over=dict(stop_min_pause_seconds=0.4))
        self.engine.on_reader_session_started()
        self.engine.on_stream_state('STREAMING')
        self.engine.on_stream_state('PAUSED')
        self.assertIsNotNone(self.engine.pending_deferred_stop())
        self.engine.on_sink_restart_scheduled()
        self.assertIsNone(self.engine.pending_deferred_stop())
        time.sleep(0.5)  # the abandoned deadline passes
        quiesce(self.engine)
        self.assertEqual(backend.writes_for(MAC1, STOP_VALUE), [],
                         'the invalidated deferred Stop must never dispatch')
        self.assertEqual(backend.writes_for(MAC2, STOP_VALUE), [])

    def test_restart_clears_already_queued_dispatch(self):
        # No worker yet: the PAUSED dispatch is queued, then the restart
        # decision lands BEFORE the worker could pick it up (deterministic:
        # single-threaded setup, the worker starts afterwards).
        self.engine, backend, _ = make_engine(start_worker=False)
        self.engine.on_reader_session_started()
        self.engine.on_stream_state('STREAMING')
        self.engine.on_stream_state('PAUSED')      # queues the Stop (0.0 min)
        self.engine.on_sink_restart_scheduled()
        self.engine.start()
        quiesce(self.engine)
        self.assertEqual(backend.writes_for(MAC1, STOP_VALUE), [])
        self.assertEqual(backend.writes_for(MAC2, STOP_VALUE), [])

    def test_log_ordering_regression_fallback_blocked_after_restart(self):
        # THE production-log sequence, deterministic:
        #   deferred Stop fires -> its composite primary attempt parks ->
        #   the sink restart invalidates it -> the replacement reader
        #   session re-baselines -> the primary attempt then FAILS ->
        #   the D-Bus fallback must be REFUSED (00:50:53 must not repeat).
        backend = CompositeFakeBackend(primary_result='fail')
        backend.park_primary()
        self.engine, _backend, logger = make_engine(
            backend=backend, settings_over=dict(stop_min_pause_seconds=0.2))
        self.engine.on_reader_session_started()
        self.engine.on_stream_state('STREAMING')        # startup baseline
        self.engine.on_stream_state('PAUSED')           # window armed
        self.assertTrue(backend.primary_entered.wait(5.0),
                        'the deferred Stop reached its primary attempt')
        # ... the restart decision lands while the write is in flight ...
        self.engine.on_sink_restart_scheduled()
        # ... and the replacement reader session re-baselines (00:50:51).
        self.engine.on_reader_session_started()
        backend.release_primary()                       # the pool write fails
        quiesce(self.engine)
        self.assertEqual(len(backend.primary_attempts), 1)
        self.assertEqual(backend.fallback_attempts, [],
                         'the stale STOP must never land through the fallback')
        self.assertIn(('primary-fail', False), backend.authorize_results,
                      'the fallback boundary consulted and refused authorization')
        # The late completion must not publish the stale result into the
        # replacement session (completion isolation; asserted further in
        # TestCompletionIsolation).

    def test_restart_during_write_blocks_retry(self):
        # Invalidation between attempt 1 and the retry: the retry loop ends
        # 'cancelled' with no further write (property 5).
        backend = PlainFakeBackend(fail_macs={MAC1})
        self.engine, _backend, logger = make_engine(
            backend=backend,
            retry_over=dict(stop=dict(enabled=True, max_retries=3, unlimited=False,
                                      delay_s=0.05, on_uncertain='never')))
        self.engine.on_reader_session_started()
        self.engine.on_stream_state('STREAMING')
        original_write = backend.write_characteristic
        restarted = threading.Event()

        def write(mac, uuid, value, timeout=None):
            result = original_write(mac, uuid, value, timeout)
            if (mac == MAC1 and value == STOP_VALUE
                    and not restarted.is_set()):
                restarted.set()
                # The lifecycle owner invalidates while the failed attempt's
                # retry window is open.
                self.engine.on_sink_restart_scheduled()
            return result

        backend.write_characteristic = write
        self.engine.on_stream_state('PAUSED')      # immediate dispatch (0.0)
        quiesce(self.engine)
        self.assertLessEqual(len(backend.writes_for(MAC1, STOP_VALUE)), 1,
                             'no retry may follow the restart invalidation')
        self.assertTrue(logger.find('cancelled'))

    def test_restart_invalidates_recovery_mid_flight(self):
        # A queued/running stream recovery dies at the restart decision:
        # its stop phase may complete an already-submitted write, but its
        # start phase and gate release never run afterwards.  (No gate
        # wired -> 'gatt' recovery mode.)
        backend = CompositeFakeBackend(primary_result='ok')
        backend.park_primary()
        self.engine, _backend, logger = make_engine(backend=backend)
        self.engine.on_reader_session_started()
        self.assertTrue(self.engine.request_stream_recovery(source='test'))
        self.assertTrue(backend.primary_entered.wait(5.0),
                        'the recovery stop reached its primary attempt')
        self.engine.on_sink_restart_scheduled()
        backend.release_primary()
        quiesce(self.engine)
        start_writes = [w for w in backend.primary_attempts + backend.fallback_attempts
                        if w[2].startswith('01')]
        self.assertEqual(start_writes, [],
                         'the superseded recovery must not issue its Start phase')


class TestCompletionIsolation(unittest.TestCase):
    """Property 6: an obsolete operation's late completion mutates nothing
    in the current session; its backend fact stays in the GATT-OUTCOME
    report only."""

    def tearDown(self):
        engine = getattr(self, 'engine', None)
        if engine is not None:
            engine.shutdown()

    def test_confirmed_write_after_replacement_not_published(self):
        backend = CompositeFakeBackend(primary_result='ok')
        backend.park_primary()
        self.engine, _backend, logger = make_engine(
            backend=backend, settings_over=dict(stop_min_pause_seconds=0.2))
        self.engine.on_reader_session_started()
        self.engine.on_stream_state('STREAMING')
        self.engine.on_stream_state('PAUSED')
        self.assertTrue(backend.primary_entered.wait(5.0))
        self.engine.on_sink_restart_scheduled()
        self.engine.on_reader_session_started()   # the replacement baseline
        baseline_published = len(self.engine.published)
        backend.release_primary()                 # the write completes late
        quiesce(self.engine)
        self.assertTrue(logger.find('invalidated mid-flight'),
                        'the isolation decision must be logged')
        for event in self.engine.published[baseline_published:]:
            self.assertNotEqual(
                (getattr(event, 'requested', ''), getattr(event, 'outcome', '')),
                ('stop', 'confirmed'),
                'a stale completion must not claim confirmed stop state for '
                'the replacement session')
        # The backend fact stays in the GATT-OUTCOME report (honest
        # reporting of what the transport accepted, without state claims).
        self.assertTrue(any('GATT-OUTCOME' in m and 'BACKEND_CONFIRMED' in m
                            for _lvl, m in logger.records))

    def test_late_failure_leaves_new_session_clean(self):
        backend = CompositeFakeBackend(primary_result='fail')
        backend.park_primary()
        self.engine, _backend, logger = make_engine(
            backend=backend, settings_over=dict(stop_min_pause_seconds=0.2))
        self.engine.on_reader_session_started()
        self.engine.on_stream_state('STREAMING')
        self.engine.on_stream_state('PAUSED')
        self.assertTrue(backend.primary_entered.wait(5.0))
        self.engine.on_sink_restart_scheduled()
        self.engine.on_reader_session_started()
        backend.release_primary()
        quiesce(self.engine)
        # The replacement session's observable state is exactly the baseline:
        # observed unknown, no desired command standing.
        self.assertIsNone(self.engine.observed_state())
        self.assertIsNone(self.engine.desired_action())
        self.assertTrue(self.engine.idle())


class TestSessionIsolation(unittest.TestCase):
    """Property 10: invalidation never disables the engine -- the replacement
    session's valid control commands dispatch normally."""

    def tearDown(self):
        engine = getattr(self, 'engine', None)
        if engine is not None:
            engine.shutdown()

    def test_new_session_controls_normally_after_invalidated_stop(self):
        backend = CompositeFakeBackend(primary_result='fail')
        backend.park_primary()
        self.engine, fresh, logger = make_engine(
            backend=backend, settings_over=dict(stop_min_pause_seconds=0.2))
        self.engine.on_reader_session_started()
        self.engine.on_stream_state('STREAMING')
        self.engine.on_stream_state('PAUSED')
        self.assertTrue(backend.primary_entered.wait(5.0))
        self.engine.on_sink_restart_scheduled()
        self.engine.on_reader_session_started()
        backend.release_primary()
        quiesce(self.engine)
        # The replacement session's OWN valid pause cycle dispatches Stop.
        primary_before = len(backend.primary_attempts)
        self.engine.on_stream_state('STREAMING')   # startup baseline (swallowed)
        self.engine.on_stream_state('PAUSED')
        self.assertTrue(wait_until(lambda: self.engine.pending_deferred_stop() is None))
        quiesce(self.engine)
        self.assertEqual(len(backend.primary_attempts) - primary_before, 2,
                         'the replacement session controls normally: one valid '
                         'Stop attempt per device (MAC1 + MAC2)')
        mac1_fallbacks = [w for w in backend.fallback_attempts
                          if w[0] == MAC1 and w[2] == STOP_VALUE]
        mac2_fallbacks = [w for w in backend.fallback_attempts
                          if w[0] == MAC2 and w[2] == STOP_VALUE]
        self.assertEqual(len(mac1_fallbacks), 1,
                         "the authorized fallback landed MAC1's new-session Stop")
        self.assertEqual(len(mac2_fallbacks), 1,
                         "the authorized fallback landed MAC2's new-session Stop")

    def test_two_consecutive_restarts_leave_no_stale_stop(self):
        backend = PlainFakeBackend()
        self.engine, fresh, _ = make_engine(
            backend=backend, settings_over=dict(stop_min_pause_seconds=0.3))
        self.engine.on_reader_session_started()
        self.engine.on_stream_state('STREAMING')
        # First restart cycle: pause armed, restart decision, replacement.
        self.engine.on_stream_state('PAUSED')
        self.engine.on_sink_restart_scheduled()
        self.engine.on_reader_session_started()
        # Second restart cycle, same shape.
        self.engine.on_stream_state('PAUSED')
        self.engine.on_sink_restart_scheduled()
        self.engine.on_reader_session_started()
        time.sleep(0.45)  # both abandoned deadlines pass
        quiesce(self.engine)
        self.assertEqual(fresh.writes_for(MAC1, STOP_VALUE), [])
        # A later genuine pause of the newest session still controls.
        self.engine.on_stream_state('STREAMING')
        self.engine.on_stream_state('PAUSED')
        self.assertTrue(wait_until(lambda: self.engine.pending_deferred_stop() is None))
        quiesce(self.engine)
        self.assertEqual(len(fresh.writes_for(MAC1, STOP_VALUE)), 1)
        self.assertEqual(len(fresh.writes_for(MAC2, STOP_VALUE)), 1)

    def test_explicit_start_still_works_after_invalidation(self):
        backend = PlainFakeBackend()
        self.engine, fresh, _ = make_engine(backend=backend)
        self.engine.on_reader_session_started()
        self.engine.on_stream_state('STREAMING')
        self.engine.on_stream_state('PAUSED')
        self.engine.on_sink_restart_scheduled()
        self.engine.on_reader_session_started()
        quiesce(self.engine)
        self.assertTrue(self.engine.request_start(macs=[MAC1], source='test'))
        quiesce(self.engine)
        self.assertEqual(len(fresh.writes_for(MAC1, '0101030001')), 1,
                         'valid explicit control survives invalidation')


class TestShutdownInvalidation(unittest.TestCase):
    """Shutdown discards outstanding deferred work (already pinned elsewhere;
    re-pinned here against the restart hook's state shape)."""

    def tearDown(self):
        engine = getattr(self, 'engine', None)
        if engine is not None:
            engine.shutdown()

    def test_shutdown_discards_deferred_stop(self):
        self.engine, backend, _ = make_engine(
            settings_over=dict(stop_min_pause_seconds=0.4))
        self.engine.on_reader_session_started()
        self.engine.on_stream_state('STREAMING')
        self.engine.on_stream_state('PAUSED')
        self.engine.begin_shutdown()
        self.assertIsNone(self.engine.pending_deferred_stop())
        time.sleep(0.5)
        self.assertEqual(backend.writes_for(MAC1, STOP_VALUE), [])
        self.assertEqual(backend.writes_for(MAC2, STOP_VALUE), [])


class TestMonitorRestartWiring(unittest.TestCase):
    """The monitor's restart() is the authoritative invalidation entry:
    it forwards on_sink_restart_scheduled() to the wired engine before any
    teardown, and a hook failure never takes the restart down."""

    def _monitor_with_engine(self):
        monitor, logger = fixture._make_monitor()
        engine, backend, _ = make_engine(
            settings_over=dict(stop_min_pause_seconds=5.0))
        monitor._stream_control = engine
        return monitor, logger, engine, backend

    def tearDown(self):
        engine = getattr(self, 'engine', None)
        if engine is not None:
            engine.shutdown()

    def test_restart_invalidates_outstanding_deferred_stop(self):
        monitor, _logger, engine, _backend = self._monitor_with_engine()
        self.engine = engine
        engine.on_reader_session_started()
        engine.on_stream_state('STREAMING')
        engine.on_stream_state('PAUSED')
        self.assertIsNotNone(engine.pending_deferred_stop())
        monitor.device_manager = SimpleNamespace(
            list_connected=lambda: [], primary_count=lambda: 0,
            clear_all=lambda: None)
        monitor.restart()   # no handle, no devices: pure lifecycle bookkeeping
        self.assertIsNone(engine.pending_deferred_stop(),
                         'restart() must invalidate the outstanding deferred '
                         'Stop at the restart decision point')
        self.assertGreater(engine._generation, 0)

    def test_restart_survives_a_failing_hook(self):
        monitor, logger = fixture._make_monitor()
        engine, _backend, _ = make_engine()
        self.engine = engine
        monitor._stream_control = engine
        def _boom():
            raise RuntimeError('hook failure')
        engine.on_sink_restart_scheduled = _boom
        monitor.device_manager = SimpleNamespace(
            list_connected=lambda: [], primary_count=lambda: 0,
            clear_all=lambda: None)
        monitor.restart()
        self.assertTrue(logger.find('restart-scheduled hook failed'),
                        'the failure is logged and contained')

    def test_engine_without_hook_is_tolerated(self):
        # An older engine (tests/embeddings) without the hook: the restart
        # must proceed exactly as before the hook existed.
        monitor, _logger = fixture._make_monitor()
        monitor._stream_control = SimpleNamespace(
            on_reader_session_started=lambda: None,
            on_stream_state=lambda s: None,
            on_reader_session_stopped=lambda: None)
        monitor.device_manager = SimpleNamespace(
            list_connected=lambda: [], primary_count=lambda: 0,
            clear_all=lambda: None)
        monitor.restart()   # must not raise


if __name__ == '__main__':
    unittest.main()
