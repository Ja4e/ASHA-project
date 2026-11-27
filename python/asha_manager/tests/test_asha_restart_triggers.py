#!/usr/bin/env python3
"""Tests for ASHA_CONTROL.RESTART_AFTER_STOP and
ASHA_CONTROL.RESTART_ON_STREAMING_TO_PAUSED.

Both switches feed the engine's existing coordinated recovery
(request_stream_recovery: acknowledged hold, Stop, restart, release only on
readiness).  Three layers, all deterministic (events and barriers, never a
sleep as the synchronization mechanism):

* settings: defaults, independence, validation, precedence of the registered
  and canonical spellings;
* engine with scripted gates: what triggers a recovery, what never does, and
  how duplicate / overlapping / superseded requests behave;
* engine with the REAL forwarding-gate coordinator against a fake sink that
  speaks the real control-socket protocol (HOLD/RELEASE/STREAM/RESTART and the
  SUBSCRIBE event stream): readiness must be a NEW stream generation, delivered
  by events, never by polling.

Outside these tests' claims: the native sink process, PipeWire, BlueZ and the
hearing aids.
"""
import os
import sys
import tempfile
import threading
import unittest
from unittest.mock import patch

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from asha_manager.config.loader import ConfigLoader
from asha_manager.config.settings import AshaControlSettings, ForwardingHoldSettings
from asha_manager.bluetooth.retry_policy import FINAL_CONFIRMED
from test_forwarding_hold_integration import (
    MAC1, MAC2, START_HEX, STOP_HEX, FakeBackend, FakeGate, make_engine, quiesce,
)
from test_forwarding_native_recovery import (
    WAIT, EventTimeline, FakeNativeGate, NativeFakeSink, make_coordinator, ops,
)

STOP_ON = dict(restart_after_stop=True)
PAUSED_ON = dict(restart_on_streaming_to_paused=True)


class _Rig:
    """Engine + scripted gate + recording backend on one shared timeline."""

    def __init__(self, over=None, mode='native', gate_kwargs=None, backend_kwargs=None):
        self.timeline = EventTimeline()
        if mode == 'native':
            self.gate = FakeNativeGate(self.timeline, **(gate_kwargs or {}))
        else:
            self.gate = FakeGate(self.timeline, **(gate_kwargs or {}))
        self.backend = FakeBackend(self.timeline, **(backend_kwargs or {}))
        self.engine, _, self.dm, self.logger = make_engine(
            backend=self.backend, gate=self.gate, settings_over=over)
        self.engine.on_reader_session_started()
        self.engine.on_stream_state('STREAMING')      # startup baseline: no command
        quiesce(self.engine)
        self.timeline.clear()

    def ops(self):
        return ops(self.timeline)

    def count(self, name):
        return self.ops().count(name)

    def wait_op(self, name, nth=1):
        return self.timeline.wait_until(lambda items: [i[0] for i in items].count(name) >= nth)

    def close(self):
        if hasattr(self.gate, 'ready_event'):
            self.gate.ready_event.set()
        self.engine.shutdown()

    def log_has(self, text):
        return any(text in message for _level, message in self.logger.records)


class RigCase(unittest.TestCase):
    rigs = None

    def rig(self, *args, **kwargs):
        rig = _Rig(*args, **kwargs)
        self.addCleanup(rig.close)
        return rig


class TestSettings(unittest.TestCase):
    def test_defaults_preserve_existing_behavior(self):
        settings = AshaControlSettings()
        self.assertIs(settings.restart_after_stop, False)
        self.assertIs(settings.restart_on_streaming_to_paused, False)

    def test_the_switches_are_independent(self):
        self.assertIs(AshaControlSettings(restart_after_stop=True).restart_on_streaming_to_paused, False)
        self.assertIs(AshaControlSettings(restart_on_streaming_to_paused=True).restart_after_stop, False)

    def test_non_boolean_values_are_rejected(self):
        for name in ('restart_after_stop', 'restart_on_streaming_to_paused'):
            for bad in (1, 'true', None):
                with self.assertRaises(ValueError):
                    AshaControlSettings(**{name: bad})

    def test_registered_and_canonical_spellings_resolve_identically(self):
        for registered, canonical in (
                ('ASHA_CONTROL.RESTART_AFTER_STOP',
                 'ASHA.STREAM.CONTROL.RECOVERY.RESTART_AFTER_STOP'),
                ('ASHA_CONTROL.RESTART_ON_STREAMING_TO_PAUSED',
                 'ASHA.STREAM.CONTROL.RECOVERY.RESTART_ON_STREAMING_TO_PAUSED')):
            with patch.dict('os.environ', {}, clear=True):
                old_style = ConfigLoader({}, file_data={'ASHA_CONTROL': {registered.split('.')[1]: True}})
                new_style = ConfigLoader({}, file_data={'ASHA': {'STREAM': {'CONTROL': {'RECOVERY': {
                    canonical.split('.')[-1]: True}}}}})
                self.assertIs(old_style.get_raw(registered), True)
                self.assertIs(new_style.get_raw(registered), True)

    def test_explicit_false_in_a_higher_source_overrides_true_below_it(self):
        key = 'ASHA_CONTROL.RESTART_AFTER_STOP'
        file_true = {'ASHA_CONTROL': {'RESTART_AFTER_STOP': True}}
        with patch.dict('os.environ', {'ASHA_ASHA_CONTROL_RESTART_AFTER_STOP': 'false'}, clear=True):
            self.assertEqual(str(ConfigLoader({}, file_data=file_true).get_raw(key)).lower(), 'false')
        with patch.dict('os.environ', {}, clear=True):
            self.assertIs(ConfigLoader({}, file_data={'ASHA_CONTROL': {'RESTART_AFTER_STOP': False}}).get_raw(key), False)


class TestRestartAfterStop(RigCase):
    def test_disabled_never_recovers(self):
        rig = self.rig()
        rig.engine.on_stream_state('PAUSED')
        quiesce(rig.engine)
        self.assertEqual(rig.ops(), ['write', 'write'])
        self.assertEqual([w[2] for w in rig.backend.writes], [STOP_HEX, STOP_HEX])

    def test_acknowledged_stop_runs_one_native_recovery(self):
        rig = self.rig(STOP_ON)
        rig.gate.ready_event.set()
        rig.engine.on_stream_state('PAUSED')
        self.assertTrue(rig.wait_op('gate-release'))
        quiesce(rig.engine)
        self.assertEqual(rig.ops(), ['write', 'write', 'gate-hold', 'write', 'write',
                                     'gate-restart', 'gate-wait', 'gate-release'])
        self.assertEqual(rig.gate.restart_calls, 1)

    def test_acknowledged_stop_runs_one_gatt_recovery(self):
        rig = self.rig(STOP_ON, mode='gatt')
        rig.engine.on_stream_state('PAUSED')
        self.assertTrue(rig.wait_op('gate-release'))
        quiesce(rig.engine)
        self.assertEqual(rig.ops(), ['write', 'write', 'gate-hold', 'write', 'write',
                                     'write', 'write', 'gate-release'])
        written = [w[2] for w in rig.backend.writes]
        self.assertEqual(written, [STOP_HEX] * 4 + [START_HEX] * 2)

    def test_failed_stop_does_not_restart(self):
        rig = self.rig(STOP_ON, backend_kwargs=dict(fail_macs=[MAC1, MAC2]))
        rig.engine.on_stream_state('PAUSED')
        quiesce(rig.engine)
        self.assertNotIn('gate-hold', rig.ops())
        self.assertTrue(rig.log_has('restart after stop not triggered'))

    def test_uncertain_stop_does_not_restart(self):
        rig = self.rig(STOP_ON, backend_kwargs=dict(timeout_macs=[MAC1, MAC2]))
        rig.engine.on_stream_state('PAUSED')
        quiesce(rig.engine)
        self.assertNotIn('gate-hold', rig.ops())

    def test_one_device_failing_blocks_the_restart(self):
        rig = self.rig(STOP_ON, backend_kwargs=dict(fail_macs=[MAC2]))
        rig.engine.on_stream_state('PAUSED')
        quiesce(rig.engine)
        self.assertNotIn('gate-hold', rig.ops())

    def test_two_devices_and_duplicate_reports_restart_once(self):
        rig = self.rig(STOP_ON)
        rig.gate.ready_event.set()
        rig.engine.on_stream_state('PAUSED')
        rig.engine.on_stream_state('PAUSED')
        rig.engine.on_stream_state('PAUSED')
        self.assertTrue(rig.wait_op('gate-release'))
        quiesce(rig.engine)
        self.assertEqual(rig.count('gate-hold'), 1)
        self.assertEqual(rig.gate.restart_calls, 1)

    def test_a_later_pause_restarts_again(self):
        rig = self.rig(STOP_ON)
        rig.gate.ready_event.set()
        for episode in (1, 2):
            rig.engine.on_stream_state('PAUSED')
            self.assertTrue(rig.wait_op('gate-release', episode))
            quiesce(rig.engine)
            rig.engine.on_stream_state('STREAMING')
            quiesce(rig.engine)
        self.assertEqual(rig.count('gate-hold'), 2)
        self.assertEqual(rig.gate.restart_calls, 2)

    def test_the_restart_follows_the_minimum_pause_deferral(self):
        rig = self.rig(dict(STOP_ON, stop_min_pause_seconds=0.2))
        rig.gate.ready_event.set()
        rig.engine.on_stream_state('PAUSED')
        self.assertEqual(rig.ops(), [])
        self.assertTrue(rig.wait_op('gate-release'))
        self.assertEqual(rig.ops()[:2], ['write', 'write'])

    def test_a_superseded_stop_does_not_restart(self):
        rig = self.rig(STOP_ON, backend_kwargs=dict(park_on=STOP_HEX))
        rig.engine.on_stream_state('PAUSED')
        self.assertTrue(rig.backend.parked.wait(WAIT))
        rig.engine.on_stream_state('STREAMING')
        rig.backend.release_parked.set()
        quiesce(rig.engine)
        self.assertNotIn('gate-hold', rig.ops())

    def test_a_stop_that_is_no_longer_current_never_restarts(self):
        rig = self.rig(STOP_ON, mode='gatt')
        confirmed = [(MAC1, FINAL_CONFIRMED), (MAC2, FINAL_CONFIRMED)]
        rig.engine._restart_after_stop(rig.engine._generation - 1, confirmed, False)
        rig.engine._restart_after_stop(rig.engine._generation, confirmed, False)   # observed STREAMING
        quiesce(rig.engine)
        self.assertEqual(rig.ops(), [])
        self.assertTrue(rig.log_has('restart after stop dropped'))

    def test_the_reader_thread_is_never_blocked(self):
        rig = self.rig(STOP_ON, backend_kwargs=dict(park_on=STOP_HEX))
        reader = threading.Thread(target=rig.engine.on_stream_state, args=('PAUSED',))
        reader.start()
        reader.join(WAIT)
        self.assertFalse(reader.is_alive(), 'on_stream_state blocked on the GATT write')
        self.assertTrue(rig.backend.parked.wait(WAIT))
        rig.backend.release_parked.set()

    def test_a_failing_restart_does_not_loop(self):
        rig = self.rig(STOP_ON, gate_kwargs=dict(), mode='native')
        rig.gate.restart_result = None
        rig.engine.on_stream_state('PAUSED')
        self.assertTrue(rig.wait_op('gate-restart'))
        quiesce(rig.engine)
        self.assertEqual(rig.count('gate-hold'), 1)
        self.assertEqual(rig.gate.restart_calls, 1)
        self.assertNotIn('gate-release', rig.ops())
        self.assertEqual(rig.gate.held_by_us(), True)

    def test_the_recoverys_own_stop_never_retriggers(self):
        rig = self.rig(STOP_ON, mode='gatt', backend_kwargs=dict(fail_macs=[MAC1, MAC2]))
        rig.engine.request_stream_recovery(source='test')
        quiesce(rig.engine)
        self.assertEqual(rig.count('gate-hold'), 1)
        self.assertFalse(rig.engine.recovery_in_flight())


class TestRestartOnStreamingToPaused(RigCase):
    def test_disabled_never_recovers(self):
        rig = self.rig()
        rig.engine.on_stream_state('PAUSED')
        quiesce(rig.engine)
        self.assertEqual(rig.ops(), ['write', 'write'])

    def test_streaming_to_paused_runs_one_native_recovery_instead_of_the_plain_stop(self):
        rig = self.rig(PAUSED_ON)
        rig.gate.ready_event.set()
        rig.engine.on_stream_state('PAUSED')
        self.assertTrue(rig.wait_op('gate-release'))
        quiesce(rig.engine)
        self.assertEqual(rig.ops(), ['gate-hold', 'write', 'write',
                                     'gate-restart', 'gate-wait', 'gate-release'])
        self.assertIsNone(rig.engine.pending_deferred_stop())

    def test_runs_one_gatt_recovery(self):
        rig = self.rig(PAUSED_ON, mode='gatt')
        rig.engine.on_stream_state('PAUSED')
        self.assertTrue(rig.wait_op('gate-release'))
        quiesce(rig.engine)
        self.assertEqual(rig.ops(), ['gate-hold', 'write', 'write', 'write', 'write', 'gate-release'])

    def test_the_first_paused_of_a_session_never_restarts(self):
        rig = self.rig(PAUSED_ON)
        rig.engine.on_reader_session_started()
        rig.engine.on_stream_state('PAUSED')
        quiesce(rig.engine)
        self.assertEqual(rig.ops(), [])
        rig.engine.on_stream_state('STREAMING')       # startup baseline
        rig.engine.on_stream_state('PAUSED')          # the first real pause
        self.assertTrue(rig.wait_op('gate-hold'))

    def test_repeated_paused_reports_restart_once(self):
        rig = self.rig(PAUSED_ON)
        rig.gate.ready_event.set()
        for _ in range(4):
            rig.engine.on_stream_state('PAUSED')
        self.assertTrue(rig.wait_op('gate-release'))
        quiesce(rig.engine)
        self.assertEqual(rig.count('gate-hold'), 1)
        self.assertEqual(rig.gate.restart_calls, 1)
        self.assertEqual([w[2] for w in rig.backend.writes], [STOP_HEX, STOP_HEX])

    def test_other_transitions_never_restart(self):
        rig = self.rig(PAUSED_ON, mode='gatt')
        rig.engine.on_stream_state('STREAMING')
        rig.engine.on_stream_state('STREAMING')
        rig.engine.on_stream_state('IDLE')
        quiesce(rig.engine)
        self.assertNotIn('gate-hold', rig.ops())

    def test_a_rapid_resume_leaves_one_recovery_and_one_release(self):
        rig = self.rig(PAUSED_ON)
        rig.engine.on_stream_state('PAUSED')
        self.assertTrue(rig.gate.waiting.wait(WAIT))
        rig.engine.on_stream_state('STREAMING')
        self.assertNotIn('gate-release', rig.ops())
        rig.gate.ready_event.set()
        self.assertTrue(rig.wait_op('gate-release'))
        quiesce(rig.engine)
        self.assertEqual(rig.count('gate-release'), 1)
        self.assertEqual([w[2] for w in rig.backend.writes], [STOP_HEX, STOP_HEX])
        self.assertTrue(rig.log_has('the recovery owns the start dispatch'))

    def test_a_new_pause_supersedes_the_running_recovery_without_overlap(self):
        rig = self.rig(PAUSED_ON, backend_kwargs=dict(park_on=STOP_HEX))
        in_flight, peak = [0], [0]
        original = rig.backend.write_characteristic

        def tracked(mac, uuid, value, timeout=None):
            in_flight[0] += 1
            peak[0] = max(peak[0], in_flight[0])
            try:
                return original(mac, uuid, value, timeout)
            finally:
                in_flight[0] -= 1
        rig.backend.write_characteristic = tracked
        rig.engine.on_stream_state('PAUSED')
        self.assertTrue(rig.backend.parked.wait(WAIT))
        rig.engine.on_stream_state('STREAMING')
        rig.engine.on_stream_state('PAUSED')
        self.assertTrue(rig.log_has('supersedes the one queued or running'))
        rig.gate.ready_event.set()
        rig.backend.release_parked.set()
        self.assertTrue(rig.wait_op('gate-release'))
        quiesce(rig.engine)
        self.assertEqual(peak[0], 1)
        self.assertEqual(rig.count('gate-release'), 1)
        self.assertEqual(rig.count('gate-hold'), 1)
        self.assertEqual(rig.gate.restart_calls, 1)
        self.assertEqual(rig.ops()[-1], 'gate-release')

    def test_the_restart_bypasses_the_minimum_pause_deferral(self):
        rig = self.rig(dict(PAUSED_ON, stop_min_pause_seconds=3600.0))
        rig.gate.ready_event.set()
        rig.engine.on_stream_state('PAUSED')
        self.assertTrue(rig.wait_op('gate-release'))
        self.assertIsNone(rig.engine.pending_deferred_stop())

    def test_without_stop_dispatch_the_ordinary_handling_applies(self):
        rig = self.rig(dict(PAUSED_ON, stop_dispatch_enabled=False), mode='gatt')
        rig.engine.on_stream_state('PAUSED')
        quiesce(rig.engine)
        self.assertEqual(rig.ops(), [])

    def test_without_start_dispatch_the_plain_stop_still_runs(self):
        rig = self.rig(dict(PAUSED_ON, start_dispatch_enabled=False), mode='gatt')
        rig.engine.on_stream_state('PAUSED')
        quiesce(rig.engine)
        self.assertEqual(rig.ops(), ['write', 'write'])

    def test_the_reader_thread_is_never_blocked(self):
        rig = self.rig(PAUSED_ON, backend_kwargs=dict(park_on=STOP_HEX))
        reader = threading.Thread(target=rig.engine.on_stream_state, args=('PAUSED',))
        reader.start()
        reader.join(WAIT)
        self.assertFalse(reader.is_alive())
        self.assertTrue(rig.backend.parked.wait(WAIT))
        rig.gate.ready_event.set()
        rig.backend.release_parked.set()

    def test_a_failing_restart_does_not_loop(self):
        rig = self.rig(PAUSED_ON)
        rig.gate.restart_result = None
        rig.engine.on_stream_state('PAUSED')
        self.assertTrue(rig.wait_op('gate-restart'))
        quiesce(rig.engine)
        self.assertEqual(rig.count('gate-hold'), 1)
        self.assertEqual(rig.gate.restart_calls, 1)
        self.assertNotIn('gate-release', rig.ops())

    def test_a_pause_after_a_sink_restart_decision_is_not_a_streaming_to_paused_transition(self):
        rig = self.rig(PAUSED_ON, mode='gatt')
        rig.engine.on_sink_restart_scheduled()          # observed state forgotten, baseline kept
        rig.engine.on_stream_state('PAUSED')
        quiesce(rig.engine)
        self.assertNotIn('gate-hold', rig.ops())
        self.assertTrue(rig.log_has('not a STREAMING -> PAUSED transition'))
        rig.engine.on_stream_state('STREAMING')
        rig.engine.on_stream_state('PAUSED')
        self.assertTrue(rig.wait_op('gate-hold'))

    def test_a_new_reader_session_discards_the_pause_claim(self):
        rig = self.rig(PAUSED_ON)
        rig.gate.ready_event.set()
        rig.engine.on_stream_state('PAUSED')
        self.assertTrue(rig.wait_op('gate-release'))
        quiesce(rig.engine)
        rig.engine.on_reader_session_started()
        rig.engine.on_stream_state('STREAMING')
        rig.engine.on_stream_state('PAUSED')
        self.assertTrue(rig.wait_op('gate-hold', 2))


class TestSharedRecoveryAndForwardingSafety(RigCase):
    def test_both_triggers_enabled_restart_once_per_pause(self):
        rig = self.rig(dict(STOP_ON, **PAUSED_ON))
        rig.gate.ready_event.set()
        rig.engine.on_stream_state('PAUSED')
        self.assertTrue(rig.wait_op('gate-release'))
        quiesce(rig.engine)
        self.assertEqual(rig.count('gate-hold'), 1)
        self.assertEqual(rig.gate.restart_calls, 1)

    def test_each_trigger_works_without_the_other(self):
        stop_only = self.rig(STOP_ON)
        stop_only.gate.ready_event.set()
        stop_only.engine.on_stream_state('PAUSED')
        self.assertTrue(stop_only.wait_op('gate-release'))
        self.assertEqual(stop_only.ops()[:2], ['write', 'write'])
        paused_only = self.rig(PAUSED_ON)
        paused_only.gate.ready_event.set()
        paused_only.engine.on_stream_state('PAUSED')
        self.assertTrue(paused_only.wait_op('gate-release'))
        self.assertEqual(paused_only.ops()[0], 'gate-hold')

    def test_a_pause_during_an_explicit_recovery_still_gets_its_own_restart(self):
        rig = self.rig(STOP_ON, backend_kwargs=dict(park_on=STOP_HEX))
        rig.gate.ready_event.set()
        self.assertTrue(rig.engine.request_stream_recovery(source='test'))
        self.assertTrue(rig.backend.parked.wait(WAIT))
        rig.engine.on_stream_state('PAUSED')
        rig.backend.release_parked.set()
        self.assertTrue(rig.wait_op('gate-release'))
        quiesce(rig.engine)
        self.assertEqual(rig.count('gate-release'), 1)
        self.assertFalse(rig.engine.recovery_in_flight())

    def test_duplicate_requests_during_an_active_recovery_are_absorbed(self):
        rig = self.rig(STOP_ON)
        self.assertTrue(rig.engine.request_stream_recovery(source='test'))
        self.assertTrue(rig.gate.waiting.wait(WAIT))
        self.assertTrue(rig.engine.request_stream_recovery(source='test'))
        rig.gate.ready_event.set()
        self.assertTrue(rig.wait_op('gate-release'))
        quiesce(rig.engine)
        self.assertEqual(rig.gate.restart_calls, 1)

    def test_an_unacknowledged_hold_aborts_before_any_stop(self):
        rig = self.rig(PAUSED_ON, gate_kwargs=dict(hold_result=False))
        rig.engine.on_stream_state('PAUSED')
        self.assertTrue(rig.wait_op('gate-hold'))
        quiesce(rig.engine)
        self.assertEqual(rig.ops(), ['gate-hold'])
        self.assertEqual(rig.backend.writes, [])

    def test_a_restart_that_is_only_accepted_never_releases(self):
        rig = self.rig(PAUSED_ON)
        rig.engine.on_stream_state('PAUSED')
        self.assertTrue(rig.gate.waiting.wait(WAIT))
        self.assertEqual(rig.count('gate-restart'), 1)
        self.assertEqual(rig.count('gate-release'), 0)
        self.assertEqual(rig.gate.held_by_us(), True)

    def test_a_readiness_timeout_keeps_forwarding_held(self):
        rig = self.rig(PAUSED_ON)
        rig.gate.ready_result = 'timeout'
        rig.gate.ready_event.set()
        rig.engine.on_stream_state('PAUSED')
        self.assertTrue(rig.wait_op('gate-wait'))
        quiesce(rig.engine)
        self.assertNotIn('gate-release', rig.ops())
        self.assertEqual(rig.gate.held_by_us(), True)

    def test_shutdown_during_recovery_returns_and_never_releases(self):
        rig = self.rig(PAUSED_ON)
        rig.engine.on_stream_state('PAUSED')
        self.assertTrue(rig.gate.waiting.wait(WAIT))
        done = threading.Thread(target=rig.engine.shutdown)
        done.start()
        done.join(WAIT)
        self.assertFalse(done.is_alive(), 'shutdown did not complete')
        self.assertNotIn('gate-release', rig.ops())
        rig.engine.on_stream_state('STREAMING')
        rig.engine.on_stream_state('PAUSED')
        self.assertEqual(rig.count('gate-hold'), 1)

    def test_both_triggers_log_their_configuration_once_at_start(self):
        rig = self.rig(dict(STOP_ON))
        self.assertTrue(rig.log_has('restart-after-stop=True, restart-on-streaming-to-paused=False'))


class TestRealCoordinatorReadiness(unittest.TestCase):
    """Real ForwardingGateCoordinator + fake sink over a real AF_UNIX socket."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.path = os.path.join(self.tmp.name, 'control.sock')
        self.sink = NativeFakeSink(self.path)
        self.sink.start()
        self.coordinator, _ = make_coordinator(self.path, ready_timeout=10.0)
        self.timeline = EventTimeline()
        self.backend = FakeBackend(self.timeline)

    def tearDown(self):
        self.engine.shutdown()
        self.coordinator.shutdown()
        self.sink.stop()
        self.tmp.cleanup()

    def build(self, over):
        self.engine, _, _, _ = make_engine(
            backend=self.backend, gate=self.coordinator, settings_over=over)
        self.engine.on_reader_session_started()
        self.engine.on_stream_state('STREAMING')
        quiesce(self.engine)

    def wait_sink(self, text):
        deadline_ok = threading.Event()

        def poll():
            while not deadline_ok.is_set():
                with self.sink.lock:
                    if text in self.sink.received:
                        deadline_ok.set()
                        return
                deadline_ok.wait(0.005)
        thread = threading.Thread(target=poll, daemon=True)
        thread.start()
        thread.join(WAIT)
        with self.sink.lock:
            return text in self.sink.received

    def run_case(self, over, trigger):
        self.build(over)
        trigger()
        self.assertTrue(self.wait_sink('RESTART'))
        with self.sink.lock:
            queries_at_restart = self.sink.stream_queries
            wire = list(self.sink.received)
        self.assertNotIn('RELEASE', wire)
        self.assertTrue(self.sink.held)
        self.assertEqual(self.sink.subscriber_count(), 1)
        self.sink.publish_event(state='STREAMING', generation=1)      # the OLD stream
        marker = len(self.sink.received)
        self.sink.complete_restart()                                   # a NEW generation
        self.assertTrue(self.wait_sink('RELEASE'))
        with self.sink.lock:
            wire = list(self.sink.received)
            self.assertGreaterEqual(wire.index('RELEASE'), marker)
            self.assertEqual(self.sink.stream_queries, queries_at_restart,
                             'the readiness wait must not poll STREAM')
        self.assertFalse(self.sink.held)
        self.assertEqual(wire.count('HOLD'), 1)
        self.assertEqual(wire.count('RESTART'), 1)

    def test_paused_trigger_releases_only_for_a_new_generation_without_polling(self):
        self.run_case(PAUSED_ON, lambda: self.engine.on_stream_state('PAUSED'))

    def test_stop_trigger_releases_only_for_a_new_generation_without_polling(self):
        self.run_case(STOP_ON, lambda: self.engine.on_stream_state('PAUSED'))


if __name__ == '__main__':
    unittest.main()
