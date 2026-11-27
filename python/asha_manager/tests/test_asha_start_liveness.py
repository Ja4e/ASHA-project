#!/usr/bin/env python3
"""Regression tests for the 2026-09-21 12:46:40 real-hardware incident.

User report (abridged): "do not start ASHA when primary is gone / Device
My Hearing Device lost / and whats even gone / after ASHA is on / no
attempts reconnecting back afterwards".

Log facts (upload/Pasted Content_1790052560210.txt):
  12:46:29  reconnect succeeded, post-connect tail started
  12:46:29-40  services_resolved_wait polls for 9.489s
  12:46:40  WARNING "Device My Hearing Device lost"  (aid dropped
            mid-tail; ConnectionMonitor removed it and published
            DeviceDisconnected)
  12:46:40  "ServicesResolved not observed ... proceeding to ASHA
            anyway" -> ASHA_PROCESS_CREATED pid=2117817 -- the sink was
            started against a device that no longer existed
  12:46:41-12:47:49+  the aid re-advertised every ~2s ("prior session
            ended, reconnect eligible") and every single rediscovery was
            "REJECTED reason=deduplicated: already in scanner processed
            set" -- zero reconnect attempts, system dead silently.

Two production defects, pinned here:

1. ASHA start had NO device-liveness gate (connector._run_post_connect_tail
   -> _do_asha_start): the tail can spend 10s+ in services_resolved_wait,
   and liveness at CONNECT time proves nothing about liveness at
   ASHA-START time.  Fix: an authoritative BlueZ Connected re-read (D-Bus
   property, the same channel that decides the connect itself) right
   before the start; False skips the start and aborts the tail, None
   (unobservable) keeps the historical behavior.

2. DeviceDisconnected never released the scanner's processed set
   (manager._on_device_disconnected): APP.PROCESSED_TTL=0 and success
   never releases, so the lost mac stayed deduplicated forever and no
   reconnect could ever dispatch.  Fix: the loss handler releases the
   mac (the Task-19 lever, now also driven by device loss) BEFORE the
   other reactions, so the next rediscovery re-dispatches a fresh
   connect.

Both fixes are process-recovery only: neither the skip nor the release
ever counts as connection evidence -- BlueZ actual state still decides
everything (the gate READS BlueZ; the release merely re-opens the
dispatch gate for BlueZ to be consulted again by a fresh attempt).
"""
import os
import sys
import threading
import unittest
from types import SimpleNamespace

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

import asha_manager.bluetooth.connector as connector_mod
from asha_manager.bluetooth.connector import BluetoothConnector

MAC = "0A:0B:0C:0D:0E:10"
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

    def find(self, needle):
        return [m for lvl, m in self.records if needle in m]


class _RecordingAshaProc:
    """asha_process stand-in that records start() calls."""

    def __init__(self, result=(12345, None, -1, False)):
        self._result = result
        self.start_calls = 0

    def start(self):
        self.start_calls += 1
        return self._result


class _RecordingDelay:
    """ConnectionDelayManager stand-in that records start() calls."""

    def __init__(self):
        self.starts = []

    def is_active(self):
        return False

    def start(self, dtype, dm):
        self.starts.append(dtype)


class _TailBackend:
    """Backend answering services_resolved() True so the tail reaches
    the ASHA-start phase instantly (no pool, no sleeps)."""

    def __init__(self):
        self.pool = None

    def services_resolved(self, mac):
        return True

    def remove(self, mac):
        pass

    def disconnect(self, mac):
        pass


def _connector_settings(**over):
    from asha_manager.config.settings import BluetoothConnectorSettings
    base = dict(
        allow_mac_replacement=False,
        max_concurrent_connect_attempts=4,
        connect_max_retries=2,
        retry_delay=0.01,
        connect_attempt_timeout=2.0,
        use_dbus=False,
        enable_async_loop=False,
        bt_cmd=["bluetoothctl"],
        remove_on_timeout=False,
        pair_trust_all=False,
        disable_discoverable_mode="none",
        pre_connect_delay=0.0,
        reconnect_secondary_enabled=False,
        gatt_volume_sec_id="0000",
        bt_connect_marker="Connection successful",
        bt_already_connected_marker="already connected",
        bt_verify_cmd="info",
        bt_connected_marker="Connected: yes",
        semaphore_timeout=2.0,
        async_timeout_buffer=0.5,
    )
    base.update(over)
    return BluetoothConnectorSettings(**base)


def _make_connector(backend=None):
    logger = _Logger()
    runtime = SimpleNamespace(
        asha_started=False, asha_handle=None, asha_lock=threading.RLock(),
        request_restart=lambda: None)
    context = SimpleNamespace(
        runtime=runtime,
        event_bus=SimpleNamespace(publish=lambda e: None),
        mode_override=None,
        re_mac=None,
        volume_value="0xff", volume_sec_value="0xff", loudness=False,
        reconnect=False, primary_devices=[NAME], secondary_devices=[],
        blacklist=[],
    )
    asha_proc = _RecordingAshaProc()
    delay = _RecordingDelay()
    conn = BluetoothConnector(
        context,
        backend=backend if backend is not None else _TailBackend(),
        device_manager=SimpleNamespace(is_connected=lambda mac: False),
        connection_delay=delay,
        asha_process=asha_proc,
        packet_loss=SimpleNamespace(should_reset_on_reconnect=lambda: False),
        reconnect_manager=SimpleNamespace(),
        settings=_connector_settings(),
        logger=logger,
        async_manager=None,
        post_connect_executor=None,
    )
    return conn, logger, asha_proc, delay


def _stub_reader(test, value):
    """Replace connector.read_device_property_bool (the gate's channel).

    value: True / False for the authoritative answer, None for
    "unobservable".  Returns the recorded (mac, prop) call list.
    Restored via addCleanup, mirroring the _hermetic_dbus_reader
    convention.
    """
    calls = []

    def fake(mac, prop, **kw):
        calls.append((mac, prop))
        return value

    real = connector_mod.read_device_property_bool
    connector_mod.read_device_property_bool = fake
    test.addCleanup(setattr, connector_mod, "read_device_property_bool", real)
    return calls


class TestAshaStartGatedOnBlueZLiveness(unittest.TestCase):
    """Fix 1: DO NOT start ASHA when the primary is gone.

    The gate re-reads org.bluez.Device1.Connected right before the
    start; False skips the start and aborts the tail.
    """

    def test_asha_start_skipped_when_bluez_reports_disconnected(self):
        """Device lost during post-connect -> no ASHA spawn, tail aborts.

        Replays the 12:46:40 incident: liveness at connect time was
        True, the aid dropped during services_resolved_wait, and the
        old code spawned the sink anyway.  With the gate, BlueZ's
        authoritative False must skip the start entirely.
        """
        conn, logger, asha_proc, delay = _make_connector()
        calls = _stub_reader(self, False)

        conn._run_post_connect_tail(MAC, NAME, "primary")

        self.assertEqual(calls, [(MAC, "Connected")],
                         "the gate must consult the authoritative BlueZ "
                         "Connected property for this mac")
        self.assertEqual(
            asha_proc.start_calls, 0,
            "ASHA must NOT be started when BlueZ says the device is gone")
        self.assertFalse(conn.runtime.asha_started)
        self.assertIsNone(conn.runtime.asha_handle)
        self.assertTrue(logger.find("ASHA start skipped for %s (%s)" % (NAME, MAC)),
                        "the skip must be visible in the log")
        self.assertTrue(logger.find("no longer connected per BlueZ"))
        self.assertEqual(
            delay.starts, [],
            "the tail must abort after the skip (no connection-delay start "
            "for a device that is already gone)")

    def test_asha_start_proceeds_when_bluez_confirms_connected(self):
        """Control: gate must not over-block a genuinely connected device."""
        conn, logger, asha_proc, _delay = _make_connector()
        _stub_reader(self, True)

        conn._run_post_connect_tail(MAC, NAME, "primary")

        self.assertEqual(asha_proc.start_calls, 1)
        self.assertTrue(conn.runtime.asha_started)
        self.assertEqual(conn.runtime.asha_handle, (12345, None, -1, False))
        self.assertFalse(logger.find("ASHA start skipped"))

    def test_asha_start_proceeds_when_liveness_unobservable(self):
        """None = cannot observe -> historical behavior (start).

        Hosts/tests without a system-bus channel get no new information;
        the gate must not silently disable ASHA start there (this is
        what keeps every pre-existing tail test and minimal wiring
        working unchanged).
        """
        conn, logger, asha_proc, _delay = _make_connector()
        _stub_reader(self, None)

        conn._run_post_connect_tail(MAC, NAME, "primary")

        self.assertEqual(asha_proc.start_calls, 1)
        self.assertTrue(conn.runtime.asha_started)
        self.assertFalse(logger.find("ASHA start skipped"))


class TestDeviceLossReleasesScannerDedup(unittest.TestCase):
    """Fix 2: DeviceDisconnected must release the scanner processed set.

    Without the release the lost mac stays deduplicated forever
    (APP.PROCESSED_TTL=0, success never releases) and every rediscovery
    is "REJECTED deduplicated: already in scanner processed set" -- the
    observed 70s+ zero-reconnect death spiral.
    """

    def _make_manager(self, order, reconnect_flag=False, secondary_enabled=False,
                      with_scanner=True):
        from asha_manager.bluetooth.manager import BluetoothManager
        mgr = BluetoothManager.__new__(BluetoothManager)
        mgr.logger = _Logger()
        if with_scanner:
            mgr.scanner = SimpleNamespace(
                release_processed=lambda mac: order.append(("release", mac)))
        else:
            mgr.scanner = None
        mgr.audio_combiner = SimpleNamespace(
            is_running=lambda: False, stop=lambda: order.append(("combiner-stop",)))
        mgr.device_manager = SimpleNamespace(
            primary_count=lambda: 0, secondary_count=lambda: 0)
        mgr._connection_delay = SimpleNamespace(
            handle_disconnect=lambda dtype, dm: order.append(("delay-reset", dtype)))
        mgr._reconnect_manager = SimpleNamespace(
            start=lambda mac, name: order.append(("reconnect-start", mac)))
        mgr._reconn_secondary_enabled = secondary_enabled
        mgr._reconnect_flag = reconnect_flag
        mgr.runtime = SimpleNamespace(request_restart=lambda: order.append(("restart",)))
        return mgr

    def test_primary_loss_releases_scanner_dedup_and_logs(self):
        order = []
        mgr = self._make_manager(order, reconnect_flag=False)

        mgr._on_device_disconnected(SimpleNamespace(
            mac=MAC, device_name=NAME, dtype="primary"))

        self.assertIn(("release", MAC), order,
                      "the loss handler must release the mac from the "
                      "scanner processed set")
        release_idx = order.index(("release", MAC))
        self.assertEqual(
            [step for step in order[:release_idx] if step[0] == "release"],
            [],
            "release must run first, before any other reaction")
        self.assertTrue(mgr.logger.find(
            "[RECONNECT] %s (%s) lost: released from scanner dispatch "
            "dedup so rediscovery can reconnect it" % (NAME, MAC)))
        self.assertEqual([s for s in order if s == ("restart",)], [],
                         "no restart requested when the reconnect flag is off")

    def test_secondary_loss_also_releases_and_reconnects(self):
        """Release is dtype-agnostic; secondary reconnect still fires."""
        order = []
        mgr = self._make_manager(order, secondary_enabled=True)

        mgr._on_device_disconnected(SimpleNamespace(
            mac=MAC, device_name=NAME, dtype="secondary"))

        self.assertIn(("release", MAC), order)
        self.assertIn(("reconnect-start", MAC), order)
        self.assertLess(order.index(("release", MAC)),
                        order.index(("reconnect-start", MAC)),
                        "the dispatch gate must be re-opened before the "
                        "secondary reconnect manager runs")

    def test_missing_scanner_wiring_is_tolerated(self):
        """Minimal/test wiring without a scanner must not raise."""
        order = []
        mgr = self._make_manager(order, with_scanner=False)

        mgr._on_device_disconnected(SimpleNamespace(
            mac=MAC, device_name=NAME, dtype="primary"))

        self.assertFalse(mgr.logger.find("[RECONNECT]"))
        self.assertEqual([s for s in order if s[0] == "delay-reset"],
                         [("delay-reset", "primary")],
                         "the remaining loss reactions still run")


if __name__ == "__main__":
    unittest.main(verbosity=2)
