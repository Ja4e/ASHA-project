#!/usr/bin/env python3
"""Regression tests for the WORKER_START -> PROCESS_SPAWN timing
instrumentation.

Real-hardware context: a ~1.966 s gap between WORKER_START and
PROCESS_SPAWN needed attribution instead of guesses.  The connector now
emits one DEBUG breakdown line per attempt:

    [PRE-CONNECT-TIMING] mac=<mac> slot_reserve=...s
        semaphore_acquire=...s mac_replace_check=...s
        pre_connect_delay=...s total_since_worker_start=...s
        (PROCESS_SPAWN follows; pre_connect_delay configured=...)

Measured answer on the real machine's defaults: APP.PRE_CONNECT_DELAY is
random:1.5,2.5 s -- a deliberate configured settle sleep -- which fully
accounts for the observed 1.966 s.  These tests pin that the breakdown
line exists, that each phase is individually attributed, and that a
configured pre-connect delay shows up as pre_connect_delay (not as
executor/lock/bluetoothctl delay).
"""
import os
import re
import sys
import threading
import time
import unittest
from unittest.mock import patch
from types import SimpleNamespace

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

from asha_manager.bluetooth import connector as connector_mod
from asha_manager.config.settings import BluetoothConnectorSettings

MAC = "0A:0B:0C:0D:0E:10"
NAME = "My Hearing Device"

SUCCESS_OUTPUT = "Attempting to connect to 0A:0B:0C:0D:0E:10\nConnection successful"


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


class _FakeDeviceManager:
    def __init__(self):
        self._connected = set()
        self._lock = threading.Lock()

    def is_connected(self, mac):
        with self._lock:
            return mac in self._connected

    def reserve_slot(self, mac, dtype):
        return True

    def release_slot(self, mac):
        pass

    def add(self, mac, name, dtype, default_vol, reserved=False):
        with self._lock:
            self._connected.add(mac)

    def remove(self, mac):
        with self._lock:
            self._connected.discard(mac)

    def find_device_by_name(self, name):
        return None

    def get_vol(self, mac, default):
        return default


def _settings(**over):
    base = dict(
        allow_mac_replacement=False,
        max_concurrent_connect_attempts=4,
        connect_max_retries=1,
        retry_delay=0.01,
        connect_attempt_timeout=2.0,
        use_dbus=False,
        enable_async_loop=False,   # sync path: deterministic, no loop thread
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


def _make_connector(backend, pre_connect_delay=0.0, logger=None, add_cleanup=None):
    from asha_manager.core.async_loop import AsyncEventLoopManager
    logger = logger or _Logger()
    mgr = AsyncEventLoopManager(_Logger(), join_timeout=2.0)
    if add_cleanup is not None:
        add_cleanup(mgr.stop)
    mgr.start()
    context = SimpleNamespace(
        runtime=SimpleNamespace(asha_started=False, asha_lock=threading.RLock(),
                                request_restart=lambda: None),
        event_bus=SimpleNamespace(publish=lambda e: None),
        mode_override=None,
        re_mac=re.compile(r"^([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}$"),
        volume_value="0xff", volume_sec_value="0xff", loudness=False,
        reconnect=False, primary_devices=[NAME], secondary_devices=[],
        blacklist=[],
    )
    conn = connector_mod.BluetoothConnector(
        context,
        backend=backend,
        device_manager=_FakeDeviceManager(),
        connection_delay=SimpleNamespace(is_active=lambda: False,
                                         start=lambda dtype, dm: None),
        asha_process=SimpleNamespace(start=lambda: (12345, None, -1, False)),
        packet_loss=SimpleNamespace(should_reset_on_reconnect=lambda: False),
        reconnect_manager=SimpleNamespace(),
        settings=_settings(pre_connect_delay=pre_connect_delay),
        logger=logger,
        async_manager=mgr,
        post_connect_executor=None,
    )
    return conn, mgr, logger


class _ScriptedBackend:
    def __init__(self, connect_script):
        self.connect_script = list(connect_script)
        self.connect_calls = []
        self._lock = threading.Lock()

    def _next(self):
        with self._lock:
            self.connect_calls.append(MAC)
            idx = min(len(self.connect_calls) - 1, len(self.connect_script) - 1)
            val = self.connect_script[idx]
        return val() if callable(val) else val

    def cmd(self, cmd, ttl=None, timeout=None, cmd_settings=None):
        args = [str(c) for c in cmd]
        if len(args) < 2:
            return ""
        if args[1] == "connect":
            return self._next()
        if args[1] == "info":
            # Verify call after a successful connect: report connected.
            return "Connected: yes"
        return ""


class TestSpawnGapTiming(unittest.TestCase):
    def setUp(self):
        # These tests exercise scripted bluetoothctl info verification, not
        # the host's real BlueZ state. Individual tests may change return_value.
        probe = patch.object(connector_mod, "read_device_property_bool", return_value=None)
        self.addCleanup(probe.stop)
        self.property_probe = probe.start()

    def _run_attempt(self, pre_connect_delay, connect_calls=1):
        backend = _ScriptedBackend([SUCCESS_OUTPUT] * connect_calls)
        command = patch.object(connector_mod, "cached_cmd", backend.cmd)
        self.addCleanup(command.stop)
        command.start()
        conn, mgr, logger = _make_connector(
            backend, pre_connect_delay=pre_connect_delay, add_cleanup=self.addCleanup)
        # Drain the owned tail before restoring either patched boundary.
        self.addCleanup(conn._post_connect_executor.shutdown, wait=True, cancel_futures=True)
        self.addCleanup(conn.close)
        t0 = time.monotonic()
        result = conn.handle_device_found(MAC, NAME)
        return result, logger, time.monotonic() - t0

    def test_breakdown_line_logged_for_every_attempt(self):
        result, logger, _ = self._run_attempt(0.0)
        self.assertTrue(result)
        lines = logger.find("[PRE-CONNECT-TIMING]")
        self.assertEqual(len(lines), 1, "exactly one breakdown line per attempt")
        line = lines[0]
        self.assertIn("mac=%s" % MAC, line)
        self.assertIn("slot_reserve=", line)
        self.assertIn("semaphore_acquire=", line)
        self.assertIn("mac_replace_check=", line)
        self.assertIn("pre_connect_delay=", line)
        self.assertIn("total_since_worker_start=", line)
        self.assertIn("PROCESS_SPAWN follows", line)
        self.assertIn("pre_connect_delay configured=0.000", line)

    def test_pre_connect_delay_is_attributed_to_pre_connect_delay(self):
        """The measured answer to the ~1.966 s question: a configured
        pre-connect delay shows up as pre_connect_delay -- NOT as
        semaphore/executor/bluetoothctl time."""
        delay = 0.4
        result, logger, total = self._run_attempt(delay)
        self.assertTrue(result)
        line = logger.find("[PRE-CONNECT-TIMING]")[0]
        m = re.search(r"pre_connect_delay=([0-9.]+)s", line)
        self.assertIsNotNone(m)
        measured = float(m.group(1))
        self.assertGreaterEqual(measured, delay - 0.05,
                                "the configured sleep must be attributed to "
                                "pre_connect_delay, not scattered elsewhere")
        self.assertLess(measured, delay + 0.5)
        # And the other phases stay negligible next to the deliberate sleep.
        m_sem = re.search(r"semaphore_acquire=([0-9.]+)s", line)
        self.assertLess(float(m_sem.group(1)), delay / 2,
                        "semaphore acquisition must not absorb the delay")
        m_slot = re.search(r"slot_reserve=([0-9.]+)s", line)
        self.assertLess(float(m_slot.group(1)), delay / 2)

    def test_total_since_worker_start_bounds_all_phases(self):
        delay = 0.25
        result, logger, wall = self._run_attempt(delay)
        line = logger.find("[PRE-CONNECT-TIMING]")[0]
        m = re.search(r"total_since_worker_start=([0-9.]+)s", line)
        total = float(m.group(1))
        self.assertGreaterEqual(total, delay - 0.05)
        self.assertLessEqual(total, wall + 0.05,
                             "the breakdown total cannot exceed the wall clock")


if __name__ == "__main__":
    unittest.main(verbosity=2)
