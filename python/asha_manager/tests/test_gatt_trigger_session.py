#!/usr/bin/env python3
"""Regression tests for the GATT state-change trigger (Task 22).

Real-hardware question: "The GATT operation is being triggered when the
audio state changes to PAUSED, and the later STREAMING state transition
is suppressed because a one-shot guard has already fired ... this does
NOT appear to happen reliably across connection/startup cycles."

The investigation (see worklog Task 22) pinned the trigger lifecycle:

  asha_pipewire_sink stdout "on_change_state old: X new: PAUSED|STREAMING"
    -> AshaMonitor._read_output (single reader thread)
      -> AshaStreamParser.feed -> {"type": "state_change", "new_state": ...}
        -> _handle_state_change_gatt
          -> one-shot flag (AshaMonitor.gatt_triggered, per READER SESSION
             == per sink process lifetime, NOT per device connection)
          -> fire_gatt_for_all_devices -> one gatt-seq-<mac> daemon thread
             per connected device -> run_device_sequence ->
             perform_gatt_operations -> bluetoothctl stdin script

  re-arm paths: "Connected: false" / "Removing bluetooth device" sink
  lines, a fresh reader session -- and, since Task 22, the authoritative
  DeviceDisconnected event (rearm_on_device_disconnected).

Defects pinned here:
  D1: a device reconnect that the SINK SURVIVES printed neither stdout
      re-arm marker -> the one-shot stayed consumed -> the new
      connection session NEVER triggered.  (The one-shot must be scoped
      to the device-connection session, not the sink process lifetime.)
  D2: the flag was consumed even when the trigger could not run (ASHA
      not running / no connected devices), burning the session's only
      shot on a suppressed trigger.
  D3: check-then-set on the flag was unsynchronized; with the new
      event-driven re-arm (publisher thread) a lock is required.
  D4: "GATT operations completed" only required bluetoothctl rc==0 --
      interactive bluetoothctl exits 0 even when the write failed
      (errors on stdout) -- and subprocess.run had no timeout, so a hung
      bluetoothctl blocked the gatt-seq thread forever.
  D5: exceptions from run_device_sequence daemon threads vanished into
      threading's excepthook (stderr only), invisible to the app log.
"""
import inspect
import os
import subprocess
import sys
import threading
import time
import unittest
from types import SimpleNamespace

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

import asha_manager.bluetooth.asha_monitor as asha_monitor_mod
from asha_manager.bluetooth.asha_monitor import AshaMonitor
from asha_manager.process.stream_parser import AshaStreamParser

MAC = "0A:0B:0C:0D:0E:10"
MAC2 = "0A:0B:0C:0D:0E:98"
NAME = "My Hearing Device"


class _Logger:
    def __init__(self):
        self.records = []

    def _rec(self, level, msg, *a, **k):
        try:
            self.records.append((level, msg % a if a else msg))
        except Exception:
            self.records.append((level, str(msg)))

    def debug(self, msg, *a, **k):
        self._rec("debug", msg, *a)

    def info(self, msg, *a, **k):
        self._rec("info", msg, *a)

    def warning(self, msg, *a, **k):
        self._rec("warning", msg, *a)

    def error(self, msg, *a, **k):
        self._rec("error", msg, *a)

    def dev(self, msg, *a, **k):
        self._rec("dev", msg, *a)

    def gatt(self, msg, *a, **k):
        self._rec("gatt", msg, *a)

    def find(self, needle):
        return [m for lvl, m in self.records if needle in m]


def _monitor_settings(**over):
    from asha_manager.config.settings import AshaMonitorSettings
    base = dict(
        critical_restart=True, restart_on_critical=True, timeout_teardown=True,
        timeout_qs=30.0, suppress_restart_during_partial=True,
        parser_line_delim="\n", parser_decode_errors="ignore",
        parser_remove_marker="Removing bluetooth device",
        parser_ring_marker="Ring Occupancy:",
        parser_ready_marker="Properties read callback",
        parser_state_marker="on_change_state",
        parser_paused_marker="PAUSED", parser_streaming_marker="STREAMING",
        re_ring_pattern="", re_remove_pattern="", re_crit_pattern="",
        re_ready_pattern="", parser_max_buf_size=65536,
        reader_join_timeout=3.0, select_timeout=0.05, read_buf_size=4096,
        lifecycle_join_timeout=5.0, drain_timeout=8.0,
    )
    base.update(over)
    return AshaMonitorSettings(**base)


def _make_monitor(devices=None, asha_running=True, allow=True):
    """Minimal real-constructor AshaMonitor for trigger unit tests."""
    logger = _Logger()
    runtime = SimpleNamespace(
        asha_started=False, asha_handle=None, asha_lock=threading.RLock(),
        get_latencies=lambda: (30, 30))
    context = SimpleNamespace(
        runtime=runtime,
        event_bus=SimpleNamespace(publish=lambda e: None),
        mode_override=None,
    )
    dm_devices = list(devices if devices is not None else [(MAC, NAME, "primary")])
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
            allow=allow, trigger_mode="increment", trigger_duration=0.0,
            frequency_int=3, volume_id="0xDF", volume_value="0xDF",
            volume_sec_id="0xDF", volume_sec_value="0xDF",
            bluetoothctl_timeout=5.0),
    )
    # Liveness guard: the real _asha_is_running needs a live pid; the
    # trigger unit tests stub it (the guard itself is exercised by the
    # lifecycle tests through real fake subprocesses).
    monitor._asha_is_running = lambda: asha_running
    return monitor, logger


class _SeqRecorder:
    """Replaces run_device_sequence so no real poke threads run."""

    def __init__(self):
        self.calls = []
        self.event = threading.Event()

    def __call__(self, mac, name, dtype):
        self.calls.append((mac, name, dtype))
        self.event.set()


def _arm_recorder(monitor):
    rec = _SeqRecorder()
    monitor.run_device_sequence = rec
    return rec


class TestOneShotSessionScoping(unittest.TestCase):
    """D1: the one-shot must follow the device-connection session."""

    def test_paused_leaves_armed_without_publishing_then_streaming_fires(self):
        from unittest.mock import Mock
        monitor, logger = _make_monitor()
        rec = _arm_recorder(monitor)
        monitor.event_bus.publish = Mock()
        for state in ("PAUSED", "CONNECTING", None):
            monitor._handle_state_change_gatt({"type": "state_change", "new_state": state})
        self.assertEqual(rec.calls, [])
        self.assertFalse(monitor.gatt_triggered)
        monitor.event_bus.publish.assert_not_called()
        monitor._handle_state_change_gatt({"type": "state_change", "new_state": "STREAMING"})
        self.assertEqual(len(rec.calls), 1)
        self.assertTrue(monitor.gatt_triggered)
        monitor.event_bus.publish.assert_called_once()

    def test_connecting_to_streaming_triggers_gatt(self):
        monitor, logger = _make_monitor()
        rec = _arm_recorder(monitor)

        monitor._handle_state_change_gatt({"type": "state_change", "new_state": "STREAMING"})
        rec.event.wait(2.0)

        self.assertEqual(rec.calls, [(MAC, NAME, "primary")])
        self.assertTrue(monitor.gatt_triggered)
        self.assertTrue(logger.find("Detected audio state change"))
        self.assertTrue(logger.find("Triggering GATT operations concurrently..."))
        self.assertTrue(logger.find("[GATT-TRIGGER] new=STREAMING decision=fired"))

    def test_repeated_streaming_ignored_in_same_session(self):
        """Repeated STREAMING must not fire twice in the same session."""
        monitor, logger = _make_monitor()
        rec = _arm_recorder(monitor)

        monitor._handle_state_change_gatt({"type": "state_change", "new_state": "STREAMING"})
        monitor._handle_state_change_gatt({"type": "state_change", "new_state": "STREAMING"})

        self.assertEqual(len(rec.calls), 1, "one poke sequence per session")
        self.assertTrue(monitor.gatt_triggered)
        self.assertTrue(logger.find(
            "[GATT-TRIGGER] state change (new: STREAMING) ignored: one-shot already fired"))

    def test_device_disconnect_rearms_for_next_connection_session(self):
        """THE Task 22 defect: a reconnect the sink survives must get a
        fresh trigger.  DeviceDisconnected is the authoritative
        session-end signal (the sink's own markers are not)."""
        monitor, logger = _make_monitor()
        rec = _arm_recorder(monitor)

        # Session 1: fire on STREAMING.
        monitor._handle_state_change_gatt({"type": "state_change", "new_state": "STREAMING"})
        self.assertEqual(len(rec.calls), 1)
        self.assertTrue(monitor.gatt_triggered)

        # Device walks away; the sink prints nothing re-arm-shaped.
        monitor.rearm_on_device_disconnected(SimpleNamespace(
            mac=MAC, device_name=NAME, dtype="primary"))

        self.assertFalse(monitor.gatt_triggered, "loss must re-arm the one-shot")
        self.assertTrue(logger.find(
            "GATT one-shot re-armed (device %s (%s) disconnected)" % (NAME, MAC)))

        # Session 2: the reconnect's STREAMING triggers AGAIN.
        monitor._handle_state_change_gatt({"type": "state_change", "new_state": "STREAMING"})
        self.assertEqual(len(rec.calls), 2,
                         "the new connection session must trigger GATT")
        self.assertTrue(monitor.gatt_triggered)

    def test_stdout_rearm_markers_still_work(self):
        """The two sink-output re-arm paths remain wired."""
        monitor, logger = _make_monitor()
        rec = _arm_recorder(monitor)
        monitor._handle_state_change_gatt({"type": "state_change", "new_state": "STREAMING"})
        self.assertTrue(monitor.gatt_triggered)

        monitor._rearm_gatt("Connected: false")
        self.assertFalse(monitor.gatt_triggered)
        monitor._handle_state_change_gatt({"type": "state_change", "new_state": "STREAMING"})
        self.assertEqual(len(rec.calls), 2)

        monitor._rearm_gatt("Removing bluetooth device")
        self.assertFalse(monitor.gatt_triggered)

    def test_rearm_without_prior_fire_is_silent(self):
        monitor, logger = _make_monitor()
        monitor._rearm_gatt("Connected: false")
        self.assertFalse(logger.find("GATT one-shot re-armed"),
                         "re-arm logs only on a real transition")


class TestParserReArmEvents(unittest.TestCase):
    """The parser must keep producing the re-arm/state events the
    reader loop dispatches on."""

    def setUp(self):
        self.parser = AshaStreamParser(logger=None)

    def test_single_line_state_changes(self):
        evts = self.parser.feed(b"on_change_state old: UNCONNECTED  new: CONNECTING\n")
        self.assertEqual(evts, [], "CONNECTING is not a trigger state")
        evts = self.parser.feed(b"on_change_state old: CONNECTING  new: PAUSED\n")
        self.assertEqual(evts, [{"type": "state_change", "new_state": "PAUSED"}])
        evts = self.parser.feed(b"on_change_state old: PAUSED  new: STREAMING\n")
        self.assertEqual(evts, [{"type": "state_change", "new_state": "STREAMING"}])

    def test_old_state_token_never_false_matches(self):
        evts = self.parser.feed(b"on_change_state old: PAUSED  new: STREAMING\n")
        self.assertEqual([e["new_state"] for e in evts], ["STREAMING"])

    def test_connected_false_event(self):
        evts = self.parser.feed(b"** INFO: Connected: false\n")
        self.assertEqual(evts, [{"type": "connected_false"}])

    def test_remove_event(self):
        evts = self.parser.feed(b"Removing bluetooth device My Hearing Device\n")
        self.assertEqual([e["type"] for e in evts], ["remove"])
        self.assertEqual(evts[0]["name"], "My Hearing Device")


class TestSuppressedTriggersStayArmed(unittest.TestCase):
    """D2: a trigger that cannot run must NOT consume the one-shot."""

    def test_asha_not_running_left_armed(self):
        monitor, logger = _make_monitor(asha_running=False)
        rec = _arm_recorder(monitor)

        monitor._handle_state_change_gatt({"type": "state_change", "new_state": "STREAMING"})

        self.assertEqual(rec.calls, [])
        self.assertFalse(monitor.gatt_triggered,
                         "suppressed trigger must leave the one-shot ARMED")
        self.assertTrue(logger.find(
            "[GATT-TRIGGER] state change (new: STREAMING) suppressed: "
            "ASHA subprocess not running (left armed)"))

        # The next transition, with ASHA up, still fires.
        monitor._asha_is_running = lambda: True
        monitor._handle_state_change_gatt({"type": "state_change", "new_state": "STREAMING"})
        self.assertEqual(len(rec.calls), 1)

    def test_no_connected_devices_left_armed(self):
        monitor, logger = _make_monitor(devices=[])
        rec = _arm_recorder(monitor)

        monitor._handle_state_change_gatt({"type": "state_change", "new_state": "STREAMING"})

        self.assertEqual(rec.calls, [])
        self.assertFalse(monitor.gatt_triggered)
        self.assertTrue(logger.find("no connected devices"))

    def test_gatt_allow_false_still_ignored(self):
        monitor, logger = _make_monitor(allow=False)
        rec = _arm_recorder(monitor)

        monitor._handle_state_change_gatt({"type": "state_change", "new_state": "STREAMING"})

        self.assertEqual(rec.calls, [])
        self.assertFalse(monitor.gatt_triggered)
        self.assertTrue(logger.find(
            "[GATT-TRIGGER] state change (new: STREAMING) ignored: GATT Allow is false"))

    def test_clean_state_silent_no_trigger(self):
        monitor, logger = _make_monitor()
        rec = _arm_recorder(monitor)
        monitor.set_clean_state(True)

        monitor._handle_state_change_gatt({"type": "state_change", "new_state": "STREAMING"})

        self.assertEqual(rec.calls, [])
        self.assertFalse(monitor.gatt_triggered)
        self.assertFalse(logger.find("Triggering GATT"))


class TestConcurrency(unittest.TestCase):
    """D3: concurrent callbacks must not double-fire."""

    def test_concurrent_state_changes_fire_exactly_once(self):
        monitor, logger = _make_monitor()
        rec = _arm_recorder(monitor)
        n = 8
        barrier = threading.Barrier(n)
        errors = []

        def worker():
            try:
                barrier.wait(timeout=5)
                monitor._handle_state_change_gatt(
                    {"type": "state_change", "new_state": "STREAMING"})
            except Exception as e:  # pragma: no cover
                errors.append(e)

        threads = [threading.Thread(target=worker) for _ in range(n)]
        for t in threads:
            t.start()
        for t in threads:
            t.join(timeout=10)

        self.assertEqual(errors, [])
        self.assertEqual(len(rec.calls), 1,
                         "exactly one poke sequence despite concurrent callbacks")
        self.assertTrue(monitor.gatt_triggered)


class TestGattOperationHonesty(unittest.TestCase):
    """D4/D5: failures must be observable and distinguishable."""

    def _fake_subprocess(self, test, run_impl):
        stub = SimpleNamespace(run=run_impl, TimeoutExpired=subprocess.TimeoutExpired)
        real = asha_monitor_mod.subprocess
        asha_monitor_mod.subprocess = stub
        test.addCleanup(setattr, asha_monitor_mod, "subprocess", real)

    def test_rc0_with_failure_output_is_not_completed(self):
        """bluetoothctl exits 0 but the write failed on stdout: the old
        code logged 'GATT operations completed' -- a lie."""
        monitor, logger = _make_monitor()
        captured = {}

        def fake_run(argv, **kw):
            captured["timeout"] = kw.get("timeout")
            return SimpleNamespace(returncode=0,
                                   stdout="[bluetoothctl] Failed to write: Not connected\n",
                                   stderr="")

        self._fake_subprocess(self, fake_run)
        monitor.perform_gatt_operations(MAC, NAME, "primary")

        self.assertEqual(captured["timeout"], 5.0, "subprocess must be bounded")
        self.assertFalse(logger.find("GATT operations completed with volume"),
                         "'completed' must not log when the write failed")
        self.assertTrue(logger.find("GATT operations FAILED for %s" % NAME))
        self.assertTrue(logger.find("marker=failed to write"))

    def test_success_logged_as_completed(self):
        monitor, logger = _make_monitor()
        self._fake_subprocess(self, lambda argv, **kw: SimpleNamespace(
            returncode=0, stdout="Attempting to connect to %s\nConnection successful\n"
                                 "Attribute %s written\n" % (MAC, "00e4"), stderr=""))

        monitor.perform_gatt_operations(MAC, NAME, "primary")

        self.assertTrue(logger.find(
            "GATT operations completed with volume 0xDF and UUID 0xDF"))
        self.assertFalse(logger.find("GATT operations FAILED"))

    def test_nonzero_rc_logged_as_failed(self):
        monitor, logger = _make_monitor()
        self._fake_subprocess(self, lambda argv, **kw: SimpleNamespace(
            returncode=1, stdout="", stderr="something broke"))

        monitor.perform_gatt_operations(MAC, NAME, "primary")

        self.assertTrue(logger.find("GATT operations FAILED for %s" % NAME))
        self.assertFalse(logger.find("GATT operations completed"))

    def test_timeout_distinguishable_from_failure(self):
        monitor, logger = _make_monitor()

        def fake_run(argv, **kw):
            raise subprocess.TimeoutExpired(cmd=argv, timeout=kw["timeout"])

        self._fake_subprocess(self, fake_run)
        monitor.perform_gatt_operations(MAC, NAME, "primary")

        self.assertTrue(logger.find("GATT operations TIMED OUT for %s" % NAME))
        self.assertFalse(logger.find("GATT operations completed"))
        self.assertFalse(logger.find("GATT operations FAILED"))

    def test_unexpected_exception_logged_not_raised(self):
        monitor, logger = _make_monitor()
        self._fake_subprocess(self, lambda argv, **kw: (_ for _ in ()).throw(
            OSError("bluetoothctl missing")))

        monitor.perform_gatt_operations(MAC, NAME, "primary")

        self.assertTrue(logger.find("GATT operations unconfirmed for %s" % NAME))

    def test_sequence_thread_survives_crash_and_logs_it(self):
        """D5: an exception inside the device sequence must reach the
        application logger, not just threading's stderr excepthook."""
        monitor, logger = _make_monitor()

        def boom(mac, name, dtype):
            raise RuntimeError("device registry gone")

        monitor.perform_gatt_operations = boom
        monitor.run_device_sequence(MAC, NAME, "primary")  # must not raise

        self.assertTrue(logger.find(
            "GATT device sequence crashed for %s (%s)" % (NAME, MAC)))


class TestFireFanOut(unittest.TestCase):
    def test_pokes_every_connected_device(self):
        monitor, logger = _make_monitor(devices=[
            (MAC, NAME, "primary"), (MAC2, "R-Phonak hearing aid", "secondary")])
        rec = _arm_recorder(monitor)

        started = monitor.fire_gatt_for_all_devices()

        self.assertEqual(started, 2)
        rec.event.wait(2.0)
        time.sleep(0.05)
        self.assertEqual(
            sorted(rec.calls),
            sorted([(MAC, NAME, "primary"), (MAC2, "R-Phonak hearing aid", "secondary")]))


class TestManagerWiring(unittest.TestCase):
    def test_device_disconnected_subscribed_to_rearm(self):
        """The event-driven re-arm must actually be wired in the
        composition root (source-level pin, same convention as the
        lifecycle abort-check pins)."""
        from asha_manager.bluetooth.manager import BluetoothManager
        src = inspect.getsource(BluetoothManager.register_events)
        self.assertIn(
            'self.event_bus.subscribe(\n            "DeviceDisconnected", '
            "self.asha_monitor.rearm_on_device_disconnected)",
            src,
            "BluetoothManager.register_events must subscribe the monitor's "
            "rearm_on_device_disconnected to DeviceDisconnected")

    def test_rearm_handler_tolerates_malformed_event(self):
        monitor, logger = _make_monitor()
        monitor.rearm_on_device_disconnected(SimpleNamespace())  # no fields
        monitor.rearm_on_device_disconnected(None)
        self.assertFalse(logger.find("GATT one-shot re-armed"),
                         "malformed events re-arm silently (flag was not fired)")

class TestTriggerEngineSeparation(unittest.TestCase):
    """The one-shot poke trigger and the ASHA-CONTROL stream-control engine
    are INDEPENDENT consumers of the same parsed state_change event
    (asha_monitor.py reader loop: _handle_state_change_gatt, then
    _stream_control_state).  The consumed one-shot never gates the engine
    and the engine's short-pause discard never touches the flag -- the
    field work order's 'a later legitimate transition can be handled after
    the one-shot has already fired' is the engine's job and keeps working.
    """

    def _wired(self, **engine_over):
        from test_asha_stream_control import make_engine, quiesce
        engine_over.setdefault("stop_min_pause_seconds", 0.0)
        engine, backend, dm, logger = make_engine(
            settings_over=engine_over, devices=[(MAC, NAME, "primary")])
        self.addCleanup(engine.shutdown)
        monitor, mlog = _make_monitor(devices=[(MAC, NAME, "primary")])
        rec = _arm_recorder(monitor)
        monitor.set_stream_control(engine)
        return engine, backend, monitor, rec, mlog, quiesce

    def _deliver(self, monitor, engine, state):
        """The reader loop's per-event dispatch order for the two consumers
        under test (the restart tracker is covered elsewhere)."""
        evt = {"type": "state_change", "new_state": state}
        monitor._handle_state_change_gatt(evt)
        monitor._stream_control_state(state)

    def test_engine_tracks_every_transition_while_trigger_fires_once(self):
        engine, backend, monitor, rec, mlog, quiesce = self._wired()
        stop_hex = engine._payload_hex("stop")
        start_hex = engine._payload_hex("start", MAC)

        # STREAMING #1: trigger consumes its one-shot and pokes once; the
        # engine swallows the startup baseline (no Start command).
        self._deliver(monitor, engine, "STREAMING")
        self.assertTrue(rec.event.wait(2.0))
        quiesce(engine)
        self.assertEqual(len(rec.calls), 1)
        self.assertEqual(backend.writes, [])

        # PAUSED: trigger not eligible (waits for STREAMING); engine Stops.
        self._deliver(monitor, engine, "PAUSED")
        quiesce(engine)
        self.assertEqual(len(backend.writes_for(MAC, stop_hex)), 1)

        # STREAMING #2: one-shot already fired (the field log's exact
        # reason string); the engine Start dispatch is unaffected.
        self._deliver(monitor, engine, "STREAMING")
        quiesce(engine)
        self.assertEqual(len(rec.calls), 1)
        self.assertTrue(mlog.find("one-shot already fired"))
        self.assertEqual(len(backend.writes_for(MAC, start_hex)), 1)

        # A later full episode: engine decides on its own merits again.
        # (Quiesce between the legs: with min pause 0.0 the Stop dispatches
        # immediately; delivering the resume before the worker drains would
        # supersede the queued Stop -- the designed latest-wins behavior.)
        self._deliver(monitor, engine, "PAUSED")
        quiesce(engine)
        self._deliver(monitor, engine, "STREAMING")
        quiesce(engine)
        self.assertEqual(len(rec.calls), 1)
        self.assertEqual(len(backend.writes_for(MAC, stop_hex)), 2)
        self.assertEqual(len(backend.writes_for(MAC, start_hex)), 2)

    def test_short_pause_discard_does_not_touch_the_trigger_flag(self):
        engine, backend, monitor, rec, mlog, quiesce = self._wired(
            stop_min_pause_seconds=0.05)
        # First STREAMING consumes the one-shot (its own policy).
        self._deliver(monitor, engine, "STREAMING")
        self.assertTrue(rec.event.wait(2.0))
        quiesce(engine)
        self.assertTrue(monitor.gatt_triggered)

        # Quick PAUSED -> STREAMING inside the minimum window: the engine
        # discards the deferred Stop (never sent); the resume itself then
        # dispatches its own Start (start dispatch enabled -- the released
        # desire makes that decision fresh).  The trigger flag is untouched
        # by the discard: it stays in whatever state the TRIGGER's own
        # policy put it -- fired here.
        self._deliver(monitor, engine, "PAUSED")
        self._deliver(monitor, engine, "STREAMING")
        quiesce(engine)
        self.assertTrue(monitor.gatt_triggered)
        self.assertEqual(len(rec.calls), 1)
        self.assertEqual(len(backend.writes_for(MAC, engine._payload_hex("stop"))), 0)
        self.assertEqual(
            len(backend.writes_for(MAC, engine._payload_hex("start", MAC))), 1)
        self.assertTrue(any(
            "pause lasted" in m and "stop not sent" in m
            for _lvl, m in engine.logger.records if isinstance(m, str)))


if __name__ == "__main__":
    unittest.main(verbosity=2)
