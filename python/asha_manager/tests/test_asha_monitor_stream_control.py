#!/usr/bin/env python3
"""Integration tests: the AshaMonitor reader thread feeds the stream-control
engine, and the RETRY.VOLUME_* policy reaches the volume trigger.

These tests run the REAL reader loop (_read_output) against a pipe fed with
the sink's real line shapes ("on_change_state old: X new: STREAMING"), so the
parser -> monitor -> engine path is exercised end to end with a fake engine
recording the calls.  Mock-based integration: no real Bluetooth, sink or
PipeWire is involved.

Pinned contracts:
* every parsed state_change transition reaches the engine exactly once
  (on_stream_state), including PAUSED, which the volume one-shot ignores;
* a new reader session calls on_reader_session_started (baseline reset) and
  on_reader_session_stopped on every exit path;
* a failing engine hook never takes the reader thread down;
* with no engine wired (the historical construction), nothing changes;
* the volume one-shot still fires for STREAMING exactly as before;
* RETRY.VOLUME_ENABLED=false preserves the legacy poke behaviour exactly
  (one unconfirmed poke ends the sequence); an explicit ON_UNCERTAIN='retry'
  policy retries the same poke slot per its budget;
* a new ASHA device connection invalidates the outstanding poke reattempts
  of sequences started under the previous connection set (remaining
  repetitions stop before their next poke, pending RETRY.VOLUME_* attempts
  end at their next cancellation check); sequences started after the new
  connection run normally.
"""
import os
import sys
import threading
import time
import unittest
from types import SimpleNamespace
from unittest.mock import patch

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

from asha_manager.bluetooth import asha_monitor
from asha_manager.bluetooth.asha_monitor import AshaMonitor
from asha_manager.config.settings import AshaMonitorSettings, RetryPolicySettings

MAC = '0A:0B:0C:0D:0E:10'
NAME = 'My Hearing Device'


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

    def dev(self, msg, *a, **k):
        self._rec('dev', msg, *a)

    def gatt(self, msg, *a, **k):
        self._rec('gatt', msg, *a)


def _monitor_settings(**over):
    base = dict(
        critical_restart=True, restart_on_critical=True, timeout_teardown=True,
        timeout_qs=30.0, suppress_restart_during_partial=True,
        parser_line_delim='\n', parser_decode_errors='ignore',
        parser_remove_marker='Removing bluetooth device',
        parser_ring_marker='Ring Occupancy:',
        parser_ready_marker='Properties read callback',
        parser_state_marker='on_change_state',
        parser_paused_marker='PAUSED', parser_streaming_marker='STREAMING',
        re_ring_pattern='', re_remove_pattern='', re_crit_pattern='',
        re_ready_pattern='', parser_max_buf_size=65536,
        reader_join_timeout=3.0, select_timeout=0.02, read_buf_size=4096,
        lifecycle_join_timeout=5.0, drain_timeout=1.0,
    )
    base.update(over)
    return AshaMonitorSettings(**base)


class FakeEngine:
    def __init__(self, fail=False):
        self.events = []
        self.fail = fail
        self.lock = threading.Lock()

    def on_reader_session_started(self):
        with self.lock:
            self.events.append('session-started')
        if self.fail:
            raise RuntimeError('engine exploded')

    def on_stream_state(self, state):
        with self.lock:
            self.events.append(('state', state))
        if self.fail:
            raise RuntimeError('engine exploded')

    def on_reader_session_stopped(self):
        with self.lock:
            self.events.append('session-stopped')
        if self.fail:
            raise RuntimeError('engine exploded')

    def states(self):
        with self.lock:
            return [e[1] for e in self.events if isinstance(e, tuple)]


def make_monitor(engine=None, devices=None, retry_settings=None, asha_running=True):
    logger = _Logger()
    runtime = SimpleNamespace(
        asha_started=False, asha_handle=None, asha_lock=threading.RLock(),
        get_latencies=lambda: (30, 30))
    context = SimpleNamespace(
        runtime=runtime,
        event_bus=SimpleNamespace(publish=lambda e: None),
        mode_override=None,
    )
    dm_devices = list(devices if devices is not None else [(MAC, NAME, 'primary')])
    monitor = AshaMonitor(
        _monitor_settings(),
        context,
        SimpleNamespace(start=lambda: None, terminate=lambda *a: None),
        None,  # packet_loss
        SimpleNamespace(disconnect=lambda mac: None),  # backend
        SimpleNamespace(list_connected=lambda: list(dm_devices)),
        logger,
        reconnect=False,
        gatt_settings=SimpleNamespace(
            allow=True, trigger_mode='increment', trigger_duration=0.0,
            frequency_int=1, volume_id='0xDF', volume_value='0xDF',
            volume_sec_id='0xDF', volume_sec_value='0xDF',
            bluetoothctl_timeout=5.0),
        retry_settings=retry_settings,
    )
    monitor._asha_is_running = lambda: asha_running
    if engine is not None:
        monitor.set_stream_control(engine)
    return monitor, logger


class _ReaderSession:
    """Runs the real reader loop against a pipe of scripted sink output."""

    def __init__(self, monitor, lines):
        self.monitor = monitor
        r, w = os.pipe()
        self.reader_fd, self.writer_fd = r, w
        runtime = monitor.runtime
        runtime.asha_handle = (4242, None, r, False)
        runtime.asha_started = True
        # The child-liveness probe is pinned against module.os by the
        # established reader contracts (test_asha_reader_profile,
        # test_asha_restart_suppression_profile); the fake pid here must
        # look alive for the scripted feed, exactly as those tests patch
        # os.kill for their scenarios.
        self._kill_patch = patch.object(asha_monitor.os, 'kill')
        self.thread = threading.Thread(
            target=monitor._read_output, name='asha-reader-test', daemon=True)
        self.lines = lines

    def __enter__(self):
        self._kill_patch.start()
        try:
            self.thread.start()
        except BaseException:
            self._kill_patch.stop()
            raise
        return self

    def __exit__(self, *exc):
        if self.thread.is_alive():
            self.stop()
        self._kill_patch.stop()
        return False

    def feed(self):
        os.write(self.writer_fd, ('\n'.join(self.lines) + '\n').encode())

    def stop(self):
        self.monitor._reader_stop.set()
        try:
            os.write(self.writer_fd, b'\x00')
        except OSError:
            pass
        self.thread.join(timeout=3.0)
        try:
            os.close(self.writer_fd)
        except OSError:
            pass
        try:
            os.close(self.reader_fd)
        except OSError:
            pass
        return not self.thread.is_alive()


STATE_LINE = 'on_change_state old: CONNECTING  new: STREAMING'
PAUSE_LINE = 'on_change_state old: STREAMING  new: PAUSED'


class TestReaderFeedsEngine(unittest.TestCase):
    def test_state_transitions_reach_engine_and_reader_survives_hooks(self):
        engine = FakeEngine()
        monitor, logger = make_monitor(engine=engine)
        with _ReaderSession(monitor, [STATE_LINE, PAUSE_LINE, STATE_LINE]) as session:
            session.feed()
            deadline = time.monotonic() + 3
            while time.monotonic() < deadline and engine.states().count('STREAMING') < 2:
                time.sleep(0.02)
            self.assertTrue(session.stop())
        self.assertEqual(engine.states(), ['STREAMING', 'PAUSED', 'STREAMING'])
        self.assertIn('session-started', engine.events)
        self.assertIn('session-stopped', engine.events)
        # The failing-hook variant proves the reader survives engine errors.
        failing = FakeEngine(fail=True)
        monitor2, _log = make_monitor(engine=failing)
        with _ReaderSession(monitor2, [STATE_LINE]) as session:
            session.feed()
            time.sleep(0.2)
            self.assertTrue(session.stop())
        self.assertTrue(any('stream-control' in m for _lvl, m in monitor2.logger.records
                            if isinstance(m, str)))

    def test_paused_reaches_engine_while_volume_one_shot_ignores_it(self):
        engine = FakeEngine()
        pokes = []
        monitor, _log = make_monitor(engine=engine)
        monitor.perform_gatt_operations = lambda mac, name, dtype: (
            pokes.append(mac) or __import__('asha_manager.bluetooth.gatt_outcome',
                                            fromlist=['GattOutcome']).GattOutcome.BACKEND_CONFIRMED)
        with _ReaderSession(monitor, [PAUSE_LINE, STATE_LINE]) as session:
            session.feed()
            deadline = time.monotonic() + 3
            while time.monotonic() < deadline and len(pokes) < 1:
                time.sleep(0.02)
            self.assertTrue(session.stop())
        self.assertEqual(engine.states(), ['PAUSED', 'STREAMING'])
        # The one-shot fired for STREAMING only (PAUSED is "waiting for STREAMING").
        self.assertEqual(pokes, [MAC])

    def test_no_engine_wired_is_fully_inert(self):
        monitor, _log = make_monitor(engine=None)
        with _ReaderSession(monitor, [STATE_LINE, PAUSE_LINE]) as session:
            session.feed()
            time.sleep(0.2)
            self.assertTrue(session.stop())


class TestVolumeRetryPolicyWiring(unittest.TestCase):
    """RETRY.VOLUME_* reaches the poke path without changing defaults."""

    def _monitor_with_policy(self, policy_spec, pokes):
        from asha_manager.bluetooth.gatt_outcome import GattOutcome
        from asha_manager.config.settings import OperationRetryPolicy
        retries = RetryPolicySettings(volume=OperationRetryPolicy(**policy_spec))
        monitor, _log = make_monitor(retry_settings=retries)

        def perform(mac, name, dtype):
            pokes.append(mac)
            return GattOutcome.UNCONFIRMED  # every poke "uncertain"

        monitor.perform_gatt_operations = perform
        return monitor

    def test_default_policy_disabled_preserves_legacy_single_attempt(self):
        pokes = []
        monitor = self._monitor_with_policy(
            dict(enabled=False, max_retries=3, unlimited=False, delay_s=0.0,
                 on_uncertain='never'), pokes)
        outcome = monitor._perform_poke_with_retries(MAC, NAME, 'primary')
        from asha_manager.bluetooth.gatt_outcome import GattOutcome
        self.assertEqual(outcome, GattOutcome.UNCONFIRMED)
        self.assertEqual(len(pokes), 1)  # exactly the legacy behaviour

    def test_uncertain_not_repeated_without_opt_in_even_when_enabled(self):
        pokes = []
        monitor = self._monitor_with_policy(
            dict(enabled=True, max_retries=3, unlimited=False, delay_s=0.0,
                 on_uncertain='never'), pokes)
        monitor._perform_poke_with_retries(MAC, NAME, 'primary')
        self.assertEqual(len(pokes), 1)  # ON_UNCERTAIN=never stops

    def test_explicit_opt_in_retries_within_budget(self):
        pokes = []
        monitor = self._monitor_with_policy(
            dict(enabled=True, max_retries=2, unlimited=False, delay_s=0.0,
                 on_uncertain='retry'), pokes)
        monitor._perform_poke_with_retries(MAC, NAME, 'primary')
        self.assertEqual(len(pokes), 3)  # initial + 2 retries

    def test_suppressed_poke_is_never_retried(self):
        from asha_manager.bluetooth.gatt_outcome import GattOutcome
        from asha_manager.config.settings import OperationRetryPolicy
        pokes = []
        retries = RetryPolicySettings(volume=OperationRetryPolicy(
            enabled=True, max_retries=5, unlimited=False, delay_s=0.0,
            on_uncertain='retry'))
        monitor, _log = make_monitor(retry_settings=retries, asha_running=False)

        def perform(mac, name, dtype):
            pokes.append(mac)
            return GattOutcome.NOT_ATTEMPTED  # ASHA subprocess gone

        monitor.perform_gatt_operations = perform
        outcome = monitor._perform_poke_with_retries(MAC, NAME, 'primary')
        self.assertEqual(outcome, GattOutcome.NOT_ATTEMPTED)
        self.assertEqual(len(pokes), 1)

    def test_confirmed_poke_never_retried(self):
        from asha_manager.bluetooth.gatt_outcome import GattOutcome
        from asha_manager.config.settings import OperationRetryPolicy
        pokes = []
        retries = RetryPolicySettings(volume=OperationRetryPolicy(
            enabled=True, max_retries=5, unlimited=True, delay_s=0.0,
            on_uncertain='retry'))
        monitor, _log = make_monitor(retry_settings=retries)
        monitor.perform_gatt_operations = lambda *a: (
            pokes.append(a) or GattOutcome.BACKEND_CONFIRMED)
        outcome = monitor._perform_poke_with_retries(MAC, NAME, 'primary')
        self.assertEqual(outcome, GattOutcome.BACKEND_CONFIRMED)
        self.assertEqual(len(pokes), 1)


class TestReadbackOutcomeRetryClassification(unittest.TestCase):
    """MAINT-001: the retry pre-classification's else-branch is reachable only
    via GattOutcome.READBACK_OBTAINED -- a value perform_gatt_operations never
    returns today, which is why the missing ``FINAL_FAILED`` import stayed
    latent.  Driving the branch directly proves:

    * the classification token exists (no NameError) and maps a read-back
      outcome to the retry engine's 'failed' verdict;
    * 'failed' is retryable per retry_policy's outcome vocabulary, so the
      engine re-pokes until its budget or the first UNCERTAIN attempt;
    * ordinary outcomes keep their pinned behaviour (covered unchanged by
      TestVolumeRetryPolicyWiring below).
    """

    def _monitor_with_volume_policy(self, max_retries, on_uncertain, pokes):
        from asha_manager.bluetooth.gatt_outcome import GattOutcome
        from asha_manager.config.settings import OperationRetryPolicy
        retries = RetryPolicySettings(volume=OperationRetryPolicy(
            enabled=True, max_retries=max_retries, unlimited=False,
            delay_s=0.0, on_uncertain=on_uncertain))
        monitor, _log = make_monitor(retry_settings=retries)
        monitor.perform_gatt_operations = lambda *a: (
            pokes.append(a) or GattOutcome.READBACK_OBTAINED)
        return monitor

    def test_readback_outcome_classifies_failed_without_nameerror(self):
        # Budget 0: the pre-classification runs, the engine consumes attempt 1
        # (FINAL_FAILED) and stops; the caller maps non-confirmed to UNCONFIRMED.
        pokes = []
        monitor = self._monitor_with_volume_policy(0, 'never', pokes)
        outcome = monitor._perform_poke_with_retries(MAC, NAME, 'primary')
        from asha_manager.bluetooth.gatt_outcome import GattOutcome
        self.assertEqual(outcome, GattOutcome.UNCONFIRMED)
        self.assertEqual(len(pokes), 1)

    def test_readback_outcome_is_classified_failed_not_uncertain(self):
        # A FINAL_FAILED attempt is 'safe to retry', so the engine issues
        # exactly one retry before the first FINAL_UNCERTAIN result (which
        # ON_UNCERTAIN='never' stops).  An UNCERTAIN pre-classification would
        # have stopped at one poke; a FINAL_FAILED one reaches two.
        pokes = []
        monitor = self._monitor_with_volume_policy(5, 'never', pokes)
        outcome = monitor._perform_poke_with_retries(MAC, NAME, 'primary')
        from asha_manager.bluetooth.gatt_outcome import GattOutcome
        self.assertEqual(outcome, GattOutcome.UNCONFIRMED)
        self.assertEqual(len(pokes), 2)

    def test_readback_outcome_retries_within_explicit_budget(self):
        pokes = []
        monitor = self._monitor_with_volume_policy(2, 'retry', pokes)
        outcome = monitor._perform_poke_with_retries(MAC, NAME, 'primary')
        from asha_manager.bluetooth.gatt_outcome import GattOutcome
        self.assertEqual(outcome, GattOutcome.UNCONFIRMED)
        self.assertEqual(len(pokes), 3)  # initial + 2 authorized retries


class TestReattemptInvalidationOnNewConnection(unittest.TestCase):
    """Field direction (2026-10-16): invalidate the reattempts on new asha.

    On the poke path a new ASHA connection (AshaMonitor.on_device_connected,
    wired by BluetoothManager) ends the previous connection set's
    outstanding reattempts: remaining sequence repetitions stop before
    their next poke and a pending RETRY.VOLUME_* retry loop ends at its
    next cancellation check.  Sequences started after the bump run
    normally.
    """

    def test_new_connection_stops_remaining_sequence_repetitions(self):
        from asha_manager.bluetooth.gatt_outcome import GattOutcome
        pokes = []
        monitor, logger = make_monitor()
        monitor._gatt_settings.frequency_int = 3
        monitor._gatt_settings.trigger_mode = 'constant'
        monitor._gatt_settings.trigger_duration = 0.01

        def perform(mac, name, dtype):
            pokes.append(mac)
            # The new ASHA lands mid-sequence, right after the first poke.
            monitor.on_device_connected(MAC)
            return GattOutcome.BACKEND_CONFIRMED

        monitor.perform_gatt_operations = perform
        monitor._run_device_sequence_locked(MAC, NAME, 'primary')
        self.assertEqual(pokes, [MAC])
        self.assertTrue(any(
            'invalidated by a new ASHA connection' in m
            for _lvl, m in logger.records if isinstance(m, str)))

    def test_new_connection_ends_pending_volume_reattempts(self):
        from asha_manager.bluetooth.gatt_outcome import GattOutcome
        from asha_manager.config.settings import OperationRetryPolicy
        pokes = []
        retries = RetryPolicySettings(volume=OperationRetryPolicy(
            enabled=True, max_retries=5, unlimited=False, delay_s=0.0,
            on_uncertain='retry'))
        monitor, logger = make_monitor(retry_settings=retries)

        def perform(mac, name, dtype):
            pokes.append(mac)
            # The new ASHA lands while the first poke's outcome is decided.
            monitor.on_device_connected(MAC)
            return GattOutcome.UNCONFIRMED

        monitor.perform_gatt_operations = perform
        outcome = monitor._perform_poke_with_retries(MAC, NAME, 'primary')
        self.assertEqual(outcome, GattOutcome.UNCONFIRMED)
        # The initial poke ran; not one authorized reattempt followed.
        self.assertEqual(len(pokes), 1)

    def test_sequence_started_after_the_bump_runs_normally(self):
        from asha_manager.bluetooth.gatt_outcome import GattOutcome
        pokes = []
        monitor, logger = make_monitor()
        monitor._gatt_settings.frequency_int = 2
        monitor._gatt_settings.trigger_mode = 'constant'
        monitor._gatt_settings.trigger_duration = 0.0
        monitor.perform_gatt_operations = lambda mac, name, dtype: (
            pokes.append(mac) or GattOutcome.BACKEND_CONFIRMED)
        monitor.on_device_connected(MAC)     # the new ASHA arrives FIRST
        monitor._run_device_sequence_locked(MAC, NAME, 'primary')
        self.assertEqual(len(pokes), 2)
        self.assertFalse(any(
            'invalidated by a new ASHA' in m
            for _lvl, m in logger.records if isinstance(m, str)))

    def test_on_device_connected_never_raises_and_is_epoch_pure(self):
        monitor, logger = make_monitor()
        monitor.on_device_connected(MAC)
        monitor.on_device_connected('')      # malformed mac: still bumps
        monitor.on_device_connected(None)
        self.assertTrue(any(
            'outstanding volume-poke reattempts invalidated' in m
            for _lvl, m in logger.records if isinstance(m, str)))


if __name__ == '__main__':
    unittest.main()
