#!/usr/bin/env python3
"""Circuit-breaker isolation proofs (field work order 2026-10-16).

Field observation (asha_manager_minpause_fix_2026-10-15, 01:21-01:26 log):
the GATT circuit breaker had opened after 5 consecutive pool failures
earlier in the session, and the operator required proof that OPENING the
breaker can never itself trigger an ASHA-CONTROL Start/Stop command, a
sink-process restart, or a GATT one-shot reset.

Source-level isolation (audited, pinned here by tests):

  * The breaker state lives ONLY in BluetoothctlPool
    (bluetooth/bluetoothctl/pool.py: _circuit_open / _circuit_open_since /
    _consecutive_failures).  A repo-wide reference sweep finds no other
    consumer; the pool emits no events and holds no callbacks.
  * While the breaker is open inside its cooldown, execute() returns False
    BEFORE argument validation and BEFORE the failure-accounting block --
    the containment is a plain boolean gate (pool.py:178-186).
  * DBusBackend.write_characteristic (backend/dbus.py:2036-2057) treats that
    False as "pool transport unavailable" and runs its D-Bus fallback INSIDE
    the same logical write -- the breaker contains the bluetoothctl
    transport without suppressing the caller's operation.
  * The stream-control engine (asha_control.py), the one-shot poke trigger
    and the sink-restart tracker (asha_monitor.py) are three independent
    consumers of the parser's state_change events; nothing can synthesize
    a transition from breaker state.

These tests compose all three consumers plus the real pool and prove both
directions: opening the breaker moves nothing, and a real transition still
reaches every feature afterwards.
"""
import os
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from test_asha_stream_control import make_engine, quiesce
from test_bluetoothctl_pool_policy import make as make_pool
from test_gatt_trigger_session import MAC, NAME, _arm_recorder, _make_monitor

POOL_MAC = 'AA:BB:CC:DD:EE:FF'
POOL_UUID = '1234'
STATE_PID = 4242


class _RecordingBus:
    """Event-bus stand-in that records every publish (GattTrigger,
    AshaRestart, ...) so 'the breaker published nothing' is assertable."""

    def __init__(self):
        self.events = []

    def publish(self, event):
        self.events.append(event)


def _trip_breaker(pool, threshold=5):
    """Drive the REAL breaker accounting to its threshold: threshold
    consecutive failed transactions open the circuit (pool.py:194-199)."""
    with patch.object(pool, '_execute_echo', return_value=False):
        for _ in range(threshold):
            assert pool.execute(POOL_MAC, POOL_UUID, 'ff') is False
    assert pool._circuit_open
    assert pool._circuit_open_since is not None


def _fresh_restart_state():
    return {'pid': STATE_PID, 'first_paused_seen': False,
            'startup_consumed': False, 'last': None, 'paused_at': None}


class TestBreakerOpeningIsIsolated(unittest.TestCase):
    """Opening the breaker at the failure threshold is inert for the
    stream-control engine, the one-shot poke trigger and the sink-restart
    tracker -- including when every feature is enabled."""

    def setUp(self):
        self._engines = []

    def tearDown(self):
        for engine in self._engines:
            engine.shutdown()

    def _harness(self, **engine_over):
        """Engine (start/stop dispatch enabled) + monitor with the one-shot
        trigger and the sink-restart feature enabled + a real pool whose
        breaker opens at 5 consecutive failures."""
        engine_over.setdefault('stop_min_pause_seconds', 0.0)
        engine, backend, dm, logger = make_engine(
            settings_over=engine_over, devices=[(MAC, NAME, 'primary')])
        self._engines.append(engine)
        monitor, mlog = _make_monitor(devices=[(MAC, NAME, 'primary')])
        monitor.set_stream_control(engine)
        rec = _arm_recorder(monitor)
        bus = _RecordingBus()
        monitor.event_bus = bus
        # The restart feature exactly as ASHA.RESTART_SINK_* enables it.
        monitor._restart_sink_on_streaming = True
        monitor._restart_sink_min_pause = 0.0
        monitor._sink_restart_state = _fresh_restart_state()
        pool = make_pool({'CIRCUIT_THRESHOLD': 5, 'CIRCUIT_COOLDOWN': 999.0})[2]
        return engine, backend, monitor, rec, bus, pool

    def _deliver(self, monitor, engine, state):
        """The reader loop's three independent consumers of one parsed
        state_change event (asha_monitor.py:1488/1499/1513)."""
        evt = {'type': 'state_change', 'new_state': state}
        monitor._handle_state_change_gatt(evt)
        monitor._stream_control_state(state)
        monitor._handle_state_change_sink_restart(evt, STATE_PID)

    def _assert_untouched(self, engine, backend, monitor, rec, bus):
        self.assertEqual(backend.writes, [])
        self.assertEqual(engine.published, [])
        self.assertIsNone(engine.desired_action())
        self.assertIsNone(engine.observed_state())
        self.assertIsNone(engine.pending_deferred_stop())
        self.assertEqual(rec.calls, [])
        self.assertEqual(bus.events, [])
        self.assertFalse(monitor._sink_restart_pending)
        self.assertFalse(monitor._restarting)

    def test_opening_at_threshold_moves_no_feature(self):
        engine, backend, monitor, rec, bus, pool = self._harness()
        _trip_breaker(pool)
        self._assert_untouched(engine, backend, monitor, rec, bus)

    def test_open_breaker_leaves_an_armed_trigger_armed(self):
        engine, backend, monitor, rec, bus, pool = self._harness()
        self.assertFalse(monitor.gatt_triggered)
        _trip_breaker(pool)
        self.assertFalse(monitor.gatt_triggered)
        self._assert_untouched(engine, backend, monitor, rec, bus)

    def test_open_breaker_leaves_a_fired_trigger_fired(self):
        engine, backend, monitor, rec, bus, pool = self._harness()
        monitor._handle_state_change_gatt(
            {'type': 'state_change', 'new_state': 'STREAMING'})
        self.assertTrue(rec.event.wait(2.0))
        self.assertEqual(len(rec.calls), 1)
        self.assertTrue(monitor.gatt_triggered)
        events_before = list(bus.events)   # the delivery's own GattTrigger
        _trip_breaker(pool)
        self.assertTrue(monitor.gatt_triggered)
        self.assertEqual(len(rec.calls), 1)
        self.assertEqual(backend.writes, [])
        self.assertEqual(bus.events, events_before)

    def test_open_breaker_leaves_a_pending_pause_timer_pending(self):
        engine, backend, monitor, rec, bus, pool = self._harness(
            stop_min_pause_seconds=30.0)
        # The baseline STREAMING is swallowed WITHOUT a generation bump, so
        # the first real pause of the session is generation 1.
        engine.on_stream_state('STREAMING')   # startup baseline: no command
        engine.on_stream_state('PAUSED')      # arms the 30s deferral
        pending = engine.pending_deferred_stop()
        self.assertIsNotNone(pending)
        self.assertEqual(pending[0], 1)
        _trip_breaker(pool)
        still = engine.pending_deferred_stop()
        self.assertIsNotNone(still)
        self.assertEqual(still[0], pending[0])
        self.assertGreaterEqual(still[1], 25.0)
        self.assertEqual(backend.writes, [])
        self.assertEqual(bus.events, [])
        self.assertEqual(rec.calls, [])

    def test_breaker_opening_neither_blocks_nor_causes_feature_actions(self):
        """Both directions with every feature enabled: the breaker trip
        itself issues nothing; the subsequent REAL transitions still reach
        all three consumers per their own gates -- and the restart fires
        only on a qualifying transition, never from the breaker."""
        engine, backend, monitor, rec, bus, pool = self._harness()
        _trip_breaker(pool)
        self._assert_untouched(engine, backend, monitor, rec, bus)

        stop_hex = engine._payload_hex('stop')
        # The Start payload's otherstate byte derives from the DEVICE mac
        # (auto mode counts the OTHER connected devices), so the expected
        # hex must be derived with the same mac the dispatch will use.
        start_hex = engine._payload_hex('start', MAC)

        # 1) STREAMING: trigger fires its one poke; engine swallows the
        #    startup baseline; restart tracker records, decides nothing.
        self._deliver(monitor, engine, 'STREAMING')
        self.assertTrue(rec.event.wait(2.0))
        quiesce(engine)
        self.assertEqual(len(rec.calls), 1)
        self.assertEqual(backend.writes, [])
        self.assertTrue(monitor._sink_restart_state['last'] == 'STREAMING')

        # 2) PAUSED: engine dispatches its own Stop; trigger waits; the
        #    restart tracker records the pause interval.
        self._deliver(monitor, engine, 'PAUSED')
        quiesce(engine)
        self.assertEqual(len(backend.writes_for(MAC, stop_hex)), 1)
        self.assertTrue(monitor._sink_restart_state['first_paused_seen'])

        # 3) STREAMING: the resume right after the first PAUSED of this
        #    process is the startup transition -- no restart, engine Start.
        self._deliver(monitor, engine, 'STREAMING')
        quiesce(engine)
        self.assertEqual(len(backend.writes_for(MAC, start_hex)), 1)
        self.assertTrue(monitor._sink_restart_state['startup_consumed'])
        self.assertFalse(monitor._sink_restart_pending)

        # 4) A later qualifying PAUSED -> STREAMING (min pause 0.0) is the
        #    restart feature's own decision -- the only AshaRestart source.
        self._deliver(monitor, engine, 'PAUSED')
        quiesce(engine)
        self._deliver(monitor, engine, 'STREAMING')
        quiesce(engine)
        self.assertTrue(monitor._sink_restart_pending)
        self.assertEqual(len(backend.writes_for(MAC, stop_hex)), 2)
        self.assertEqual(len(backend.writes_for(MAC, start_hex)), 2)

        # Event audit: GattTrigger observability events for every STREAMING
        # delivery, exactly one AshaRestart (step 4), the trigger's honest
        # NOT_ATTEMPTED outcome reports for the two ignored one-shots (the
        # field log's '[GATT-OUTCOME] ... outcome=NOT_ATTEMPTED
        # detail=one-shot already fired'), nothing else.
        names = [type(e).__name__ for e in bus.events]
        self.assertEqual(names.count('GattTrigger'), 3)
        self.assertEqual(names.count('AshaRestart'), 1)
        self.assertEqual(names.count('GattOperationResult'), 2)
        self.assertEqual(len(names), 6)
        self.assertEqual(len(rec.calls), 1)


if __name__ == '__main__':
    unittest.main()
