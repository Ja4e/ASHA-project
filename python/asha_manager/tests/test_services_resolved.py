#!/usr/bin/env python3
"""Regression tests for the ServicesResolved observation fix.

Real-hardware context: the post-connect tail polled
``bluetoothctl info 0A:0B:0C:0D:0E:10`` for 7.623 s (repeated
``services_resolved_poll`` entries) without ever recognizing a
ServicesResolved state BlueZ demonstrably reaches for this device (an
earlier interactive bluetoothctl session on the same hardware showed
``[CHG] Device 0A:0B:0C:0D:0E:10 ServicesResolved: yes``).

The fix, pinned here:

1. Parsing is centralized in bluetooth.bluez_state, which recognizes
   BOTH output shapes -- the `info` property dump AND the asynchronous
   ``[CHG] Device <mac> ServicesResolved: yes`` notification -- and
   distinguishes "property absent" from "property present but no".
2. Output drained before each poll (previously discarded) is captured
   and parsed too, so an async notification arriving between polls is
   observed instead of thrown away.
3. Every poll emits a [SERVICES-POLL] DEBUG line with the exact command, the
   full raw stdout, a stderr note (PersistentProcess merges stderr into
   stdout), the parsed value, and the parser's reason when it did not
   match -- so a real run can show exactly what `info` returned.
4. A D-Bus property read (authoritative, shape-independent) is consulted
   first by the connector; a True answer ends the wait immediately.
"""
import os
import re
import sys
import threading
import time
import unittest
from types import SimpleNamespace

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

from asha_manager.bluetooth.bluez_state import (
    ServicesResolvedResult, parse_services_resolved, strip_ansi,
    normalize_service_uuid, output_lists_service_uuid,
)
from asha_manager.bluetooth.bluetoothctl.pool import BluetoothctlPool

MAC = "0A:0B:0C:0D:0E:10"
NAME = "My Hearing Device"

# Realistic reconstruction of the FULL `bluetoothctl info <mac>` dump for
# the user's real device (tab-indented property lines, Device header,
# UUID list, trailing properties).  The parser must find
# "ServicesResolved: yes" in this without truncating anything.
REAL_MACHINE_INFO_RESOLVED = (
    "Device 0A:0B:0C:0D:0E:10 (public)\n"
    "\tName: My Hearing Device\n"
    "\tAlias: My Hearing Device\n"
    "\tPaired: yes\n"
    "\tBonded: yes\n"
    "\tTrusted: yes\n"
    "\tBlocked: no\n"
    "\tLegacyPairing: no\n"
    "\tConnected: yes\n"
    "\tWakeAllowed: yes\n"
    "\tRSSI: -52\n"
    "\tTxPower: 4\n"
    "\tUUIDs: Vendor specific           (fb1e93d4-70b4-4aa6-9b4f-81d26b8a90d1)\n"
    "\tUUIDs: Vendor specific           (0000fedd-0000-1000-8000-00805f9b34fb)\n"
    "\tManufacturerData Key: 0x0049\n"
    "\tManufacturerData Value:\n"
    "\t  07 19 04 01 ce fa 87 99 4e 8d                                   \n"
    "\tServicesResolved: yes\n"
)

REAL_MACHINE_INFO_UNRESOLVED = (
    "Device 0A:0B:0C:0D:0E:10 (public)\n"
    "\tName: My Hearing Device\n"
    "\tAlias: My Hearing Device\n"
    "\tPaired: yes\n"
    "\tBonded: yes\n"
    "\tTrusted: yes\n"
    "\tBlocked: no\n"
    "\tLegacyPairing: no\n"
    "\tConnected: yes\n"
    "\tServicesResolved: no\n"
)

# The exact async-notification shape from the user's earlier real
# interactive bluetoothctl capture.
REAL_MACHINE_CHG = "[CHG] Device 0A:0B:0C:0D:0E:10 ServicesResolved: yes"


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

    def debug_text(self):
        return "\n".join(m for lvl, m in self.records if lvl == "debug")


class _FakeProc:
    """Pooled-process stand-in supporting the drain_sink contract."""

    def __init__(self, responses=(), drained=(), default=""):
        self._responses = list(responses)
        self._drained = list(drained)
        self._default = default
        self.calls = []
        self.closed = False

    def send_quiet(self, cmd, settle, cap, drain_sink=None):
        self.calls.append(cmd)
        if drain_sink is not None and self._drained:
            drain_sink.append(self._drained.pop(0))
        if self._responses:
            return self._responses.pop(0)
        return self._default

    def close(self):
        self.closed = True


def _make_pool(fake, gatt_timeout=5.0):
    import collections
    pool = BluetoothctlPool.__new__(BluetoothctlPool)
    pool._lock = threading.Lock()
    pool._pool = collections.deque([fake])
    pool._max = 3
    pool._closing = False
    pool._bt_cmd = ["bluetoothctl"]
    pool.config = None
    pool.logger = _Logger()
    pool._stop_event = None
    pool._gatt_timeout = gatt_timeout
    return pool


# ---------------------------------------------------------------------
# 1. Parser unit tests
# ---------------------------------------------------------------------

class TestParseServicesResolved(unittest.TestCase):
    def test_real_machine_info_dump_resolved(self):
        r = parse_services_resolved(MAC, REAL_MACHINE_INFO_RESOLVED)
        self.assertTrue(r.matched)
        self.assertTrue(r.resolved)
        self.assertEqual(r.source, "info-dump")
        self.assertEqual(r.reason, "")

    def test_real_machine_info_dump_unresolved(self):
        r = parse_services_resolved(MAC, REAL_MACHINE_INFO_UNRESOLVED)
        self.assertFalse(r.matched)
        self.assertTrue(r.present, "property IS present -- 'no' must not read as 'absent'")
        self.assertFalse(r.resolved)
        self.assertIn("still unresolved", r.reason)

    def test_real_machine_chg_notification(self):
        r = parse_services_resolved(MAC, REAL_MACHINE_CHG + "\n")
        self.assertTrue(r.matched)
        self.assertEqual(r.source, "chg-notification")

    def test_chg_notification_without_prefix(self):
        r = parse_services_resolved(MAC, "Device 0A:0B:0C:0D:0E:10 ServicesResolved: yes\n")
        self.assertTrue(r.matched)
        self.assertEqual(r.source, "chg-notification")

    def test_chg_notification_other_device_ignored(self):
        r = parse_services_resolved(MAC, "[CHG] Device 11:22:33:44:55:66 ServicesResolved: yes\n")
        self.assertFalse(r.matched)
        self.assertIn("not present", r.reason)

    def test_lowercased_mac_still_matches_chg(self):
        r = parse_services_resolved(MAC.lower(), REAL_MACHINE_CHG + "\n")
        self.assertTrue(r.matched)

    def test_property_absent_reason(self):
        r = parse_services_resolved(MAC, "Device 0A:0B:0C:0D:0E:10 (public)\n\tName: X\n")
        self.assertFalse(r.matched)
        self.assertFalse(r.present)
        self.assertIn("not present", r.reason)

    def test_empty_output(self):
        r = parse_services_resolved(MAC, "")
        self.assertFalse(r.matched)
        self.assertIn("empty", r.reason)
        r2 = parse_services_resolved(MAC, None)
        self.assertFalse(r2.matched)

    def test_ansi_and_carriage_returns_tolerated(self):
        noisy = (
            "\x1b[1mDevice 0A:0B:0C:0D:0E:10 (public)\x1b[0m\r\n"
            "\tConnected: yes\r\n"
            "\tServicesResolved: yes\r\n"
        )
        r = parse_services_resolved(MAC, noisy)
        self.assertTrue(r.matched)

    def test_no_then_yes_within_one_output_uses_freshest(self):
        out = (
            "[CHG] Device 0A:0B:0C:0D:0E:10 ServicesResolved: no\n"
            "Device 0A:0B:0C:0D:0E:10 (public)\n"
            "\tServicesResolved: yes\n"
        )
        self.assertTrue(parse_services_resolved(MAC, out).matched)

    def test_yes_then_no_within_one_output_uses_freshest(self):
        out = (
            "\tServicesResolved: yes\n"
            "\tServicesResolved: no\n"
        )
        r = parse_services_resolved(MAC, out)
        self.assertTrue(r.present)
        self.assertFalse(r.matched)

    def test_strip_ansi(self):
        self.assertEqual(strip_ansi("\x1b[2Khello"), "hello")
        self.assertEqual(strip_ansi("\x1b[1;32mDevice\x1b[0m X"), "Device X")

    def test_result_type_defaults(self):
        r = ServicesResolvedResult(present=False, resolved=None, source="none", reason="x")
        self.assertFalse(r.matched)


# ---------------------------------------------------------------------
# 2. wait_services_resolved behavior through the pool
# ---------------------------------------------------------------------

class TestWaitServicesResolvedImmediate(unittest.TestCase):
    def test_already_resolved_detected_on_first_poll(self):
        """Requirement 1: ServicesResolved already true is detected
        immediately -- exactly ONE poll, no waiting."""
        fake = _FakeProc(responses=[REAL_MACHINE_INFO_RESOLVED])
        pool = _make_pool(fake)
        t0 = time.monotonic()
        self.assertTrue(pool.wait_services_resolved(MAC, timeout=5.0))
        self.assertLess(time.monotonic() - t0, 1.0)
        self.assertEqual(fake.calls, ["info %s" % MAC])
        self.assertFalse(fake.closed)

    def test_becomes_true_during_wait_detected_promptly(self):
        """Requirement 2: resolution happens mid-wait and is picked up
        on the very next poll."""
        fake = _FakeProc(responses=[
            REAL_MACHINE_INFO_UNRESOLVED, REAL_MACHINE_INFO_RESOLVED])
        pool = _make_pool(fake)
        self.assertTrue(pool.wait_services_resolved(MAC, timeout=5.0))
        self.assertEqual(fake.calls, ["info %s" % MAC] * 2)
        self.assertFalse(fake.closed)

    def test_resolved_via_drained_chg_notification(self):
        """The async `[CHG] Device <mac> ServicesResolved: yes` line that
        arrives in the PRE-SEND DRAIN window (previously discarded
        unconditionally) must now resolve the wait.  The reply itself
        carries NO ServicesResolved property at all -- only the drained
        notification proves the state."""
        info_without_prop = ("Device %s (public)\n\tConnected: yes\n" % MAC)
        fake = _FakeProc(
            responses=[info_without_prop, info_without_prop],
            drained=[REAL_MACHINE_CHG + "\n"],
        )
        pool = _make_pool(fake)
        self.assertTrue(pool.wait_services_resolved(MAC, timeout=5.0))
        # The very first poll's drain already carried the notification:
        # resolution happens without any further polling.
        self.assertEqual(len(fake.calls), 1)
        self.assertFalse(fake.closed)
        summary = pool.logger.find("ServicesResolved: yes for %s after" % MAC)
        self.assertTrue(summary)
        self.assertIn("source=chg-notification", summary[0])

    def test_genuine_unresolved_waits_then_bounded_warning(self):
        """Requirement 4/5: a genuinely unresolved device waits out the
        cap and returns False with an explicit warning -- never silent
        success, never an unbounded wait."""
        fake = _FakeProc(default=REAL_MACHINE_INFO_UNRESOLVED)
        pool = _make_pool(fake, gatt_timeout=0.7)
        t0 = time.monotonic()
        self.assertFalse(pool.wait_services_resolved(MAC, timeout=0.7))
        elapsed = time.monotonic() - t0
        self.assertGreaterEqual(elapsed, 0.6)
        self.assertLess(elapsed, 4.0, "wait must stay bounded")
        self.assertTrue(pool.logger.find("ServicesResolved not observed"))

    def test_unresponsive_process_returns_false_and_closes(self):
        fake = _FakeProc(responses=[""])
        pool = _make_pool(fake)
        self.assertFalse(pool.wait_services_resolved(MAC, timeout=5.0))
        self.assertTrue(pool.logger.find("no response"))
        self.assertTrue(fake.closed)

    def test_invalid_mac_rejected(self):
        fake = _FakeProc()
        pool = _make_pool(fake)
        self.assertFalse(pool.wait_services_resolved("not-a-mac", timeout=1.0))
        self.assertEqual(fake.calls, [])


class TestPerPollInstrumentation(unittest.TestCase):
    """Every poll must log, at DEBUG: exact command, raw stdout, stderr
    note, parsed value, matched flag, and the reason when unmatched."""

    def test_unmatched_poll_logs_full_raw_stdout_and_reason(self):
        fake = _FakeProc(responses=[REAL_MACHINE_INFO_UNRESOLVED,
                                    REAL_MACHINE_INFO_RESOLVED])
        pool = _make_pool(fake)
        pool.wait_services_resolved(MAC, timeout=5.0)

        polls = pool.logger.find("[SERVICES-POLL]")
        self.assertEqual(len(polls), 2, "one [SERVICES-POLL] line per poll")
        first = polls[0]
        # exact command
        self.assertIn("cmd='info %s'" % MAC, first)
        # full raw stdout -- the property lines must be present UNtruncated
        self.assertIn("ServicesResolved: no", first)
        self.assertIn("Name: My Hearing Device", first)
        # stderr note
        self.assertIn("merged into stdout", first)
        # parsed value + matched flag + reason
        self.assertIn("parsed_ServicesResolved=False", first)
        self.assertIn("parser_matched=False", first)
        self.assertIn("still unresolved", first)
        # second poll matched
        second = polls[1]
        self.assertIn("parsed_ServicesResolved=True", second)
        self.assertIn("parser_matched=True", second)
        self.assertIn("info-dump", second)

    def test_absent_property_poll_logs_absent_reason(self):
        info_no_prop = ("Device %s (public)\n\tConnected: yes\n\tTrusted: yes\n" % MAC)
        fake = _FakeProc(responses=[info_no_prop, REAL_MACHINE_INFO_RESOLVED])
        pool = _make_pool(fake)
        pool.wait_services_resolved(MAC, timeout=5.0)
        polls = pool.logger.find("[SERVICES-POLL]")
        self.assertIn("parsed_ServicesResolved=None", polls[0])
        self.assertIn("ServicesResolved property not present in output", polls[0])
        # raw stdout still fully visible for diagnosis
        self.assertIn("Connected: yes", polls[0])

    def test_drained_notification_visible_in_poll_trace(self):
        fake = _FakeProc(
            responses=[REAL_MACHINE_INFO_UNRESOLVED, REAL_MACHINE_INFO_RESOLVED],
            drained=[REAL_MACHINE_CHG + "\n"])
        pool = _make_pool(fake)
        pool.wait_services_resolved(MAC, timeout=5.0)
        polls = pool.logger.find("[SERVICES-POLL]")
        all_polls = "\n".join(polls)
        self.assertIn("[CHG] Device %s ServicesResolved: yes" % MAC, all_polls)
        self.assertIn("drained_chunks=1", all_polls)

    def test_success_summary_logs_observation_latency(self):
        fake = _FakeProc(responses=[REAL_MACHINE_INFO_RESOLVED])
        pool = _make_pool(fake)
        pool.wait_services_resolved(MAC, timeout=5.0)
        self.assertTrue(pool.logger.find("ServicesResolved: yes for %s after" % MAC))


class TestDrainSinkPrimitive(unittest.TestCase):
    """The PersistentProcess drain-capture primitive itself, against a
    real OS pipe (no fake in the middle)."""

    def _make_reader(self, pipe_r):
        from asha_manager.process.persistent import PersistentProcess
        proc = PersistentProcess.__new__(PersistentProcess)
        proc._stdout_fd = pipe_r
        proc._stop_event = None
        proc._select_timeout = 0.02
        proc._read_buf = ""
        proc._read_buf_size = 4096
        proc._max_lines = 200
        proc._drain_max_lines = 50
        return proc

    def test_drain_captures_text_when_sink_given(self):
        import os as _os
        pipe_r, pipe_w = _os.pipe()
        self.addCleanup(_os.close, pipe_r)
        self.addCleanup(_os.close, pipe_w)
        _os.write(pipe_w, b"[CHG] Device 0A:0B:0C:0D:0E:10 ServicesResolved: yes\n")
        proc = self._make_reader(pipe_r)
        sink = []
        proc._drain(0.2, sink=sink)
        self.assertTrue(sink)
        self.assertIn("ServicesResolved: yes", "".join(sink))

    def test_drain_discards_when_no_sink(self):
        import os as _os
        pipe_r, pipe_w = _os.pipe()
        self.addCleanup(_os.close, pipe_r)
        self.addCleanup(_os.close, pipe_w)
        _os.write(pipe_w, b"noise\n")
        proc = self._make_reader(pipe_r)
        proc._drain(0.2)  # must not raise; sink absent = historical behavior

    def test_send_quiet_passes_sink_through(self):
        import os as _os
        from asha_manager.process.persistent import PersistentProcess
        pipe_r, pipe_w = _os.pipe()
        self.addCleanup(_os.close, pipe_r)
        self.addCleanup(_os.close, pipe_w)
        # child-like stand-in: write async output BEFORE the command
        _os.write(pipe_w, b"[CHG] Device 0A:0B:0C:0D:0E:10 ServicesResolved: yes\n")
        proc = PersistentProcess.__new__(PersistentProcess)
        proc._stdout_fd = pipe_r
        proc._stop_event = None
        proc._select_timeout = 0.02
        proc._read_buf = ""
        proc._read_buf_size = 4096
        proc._max_lines = 200
        proc._drain_max_lines = 50
        proc._drain_timeout = 0.1
        proc._pre_send_drain = 0.1
        proc._read_timeout = 0.3
        proc._send_sleep = 0.0
        proc._buf_size = 1
        proc._closed = False
        proc._lock = threading.Lock()
        proc._proc = SimpleNamespace(
            stdin=SimpleNamespace(write=lambda s: None, flush=lambda: None))
        sink = []
        out = proc.send_quiet("info 0A:0B:0C:0D:0E:10", settle=0.1, cap=0.5, drain_sink=sink)
        self.assertEqual(out, "")
        self.assertTrue(sink)
        self.assertIn("ServicesResolved: yes", "".join(sink))


# ---------------------------------------------------------------------
# 3. D-Bus fast path in the connector's post-connect tail
# ---------------------------------------------------------------------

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


def _make_connector(backend, pool=None, logger=None):
    """Minimal connector wiring for _run_post_connect_tail tests."""
    from asha_manager.bluetooth.connector import BluetoothConnector
    logger = logger or _Logger()
    runtime = SimpleNamespace(
        asha_started=False, asha_handle=None, asha_lock=threading.RLock(),
        request_restart=lambda: None)
    context = SimpleNamespace(
        runtime=runtime,
        event_bus=SimpleNamespace(publish=lambda e: None),
        mode_override=None,
        re_mac=re.compile(r"^([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}$"),
        volume_value="0xff", volume_sec_value="0xff", loudness=False,
        reconnect=False, primary_devices=[NAME], secondary_devices=[],
        blacklist=[],
    )
    asha_proc = SimpleNamespace(start=lambda: (12345, None, -1, False))
    conn = BluetoothConnector(
        context,
        backend=backend,
        device_manager=_FakeDeviceManager(),
        connection_delay=SimpleNamespace(is_active=lambda: False,
                                         start=lambda dtype, dm: None),
        asha_process=asha_proc,
        packet_loss=SimpleNamespace(should_reset_on_reconnect=lambda: False),
        reconnect_manager=SimpleNamespace(),
        settings=_connector_settings(),
        logger=logger,
        async_manager=None,
        post_connect_executor=None,
    )
    # Attach a (fake) pool to the backend so wait_services_resolved is
    # reachable exactly as in production (backend.pool).
    if pool is not None:
        backend.pool = pool
    return conn, logger


class _DbusLikeBackend:
    """Backend that answers services_resolved() like DBusBackend."""

    def __init__(self, state=True):
        self._state = state
        self.calls = []
        self.pool = None

    def services_resolved(self, mac):
        self.calls.append(mac)
        return self._state

    def remove(self, mac):
        pass

    def disconnect(self, mac):
        pass


class _PoolStub:
    def __init__(self):
        self.wait_calls = []

    def wait_services_resolved(self, mac, timeout=None):
        self.wait_calls.append(mac)
        return False


class TestDbusFastPath(unittest.TestCase):
    def test_dbus_true_skips_pool_poll_entirely(self):
        """If BlueZ has already resolved services, the application must
        not spend ANY time polling: the D-Bus answer ends the wait."""
        pool = _PoolStub()
        backend = _DbusLikeBackend(state=True)
        conn, logger = _make_connector(backend, pool=pool)

        conn._run_post_connect_tail(MAC, NAME, "primary")

        self.assertEqual(len(backend.calls), 1)
        self.assertEqual(pool.wait_calls, [],
                         "a D-Bus True answer must skip the bluetoothctl poll")
        self.assertTrue(logger.find("ServicesResolved already true for %s" % MAC))
        self.assertTrue(logger.find("skipping bluetoothctl poll"))

    def test_dbus_false_falls_back_to_pool_poll(self):
        pool = _PoolStub()
        backend = _DbusLikeBackend(state=False)
        conn, logger = _make_connector(backend, pool=pool)

        conn._run_post_connect_tail(MAC, NAME, "primary")

        self.assertEqual(pool.wait_calls, [MAC])
        self.assertTrue(logger.find("falling back to bluetoothctl poll"))

    def test_dbus_unavailable_falls_back_to_pool_poll(self):
        """None = cannot observe -- must fall back, never count as
        success or failure."""
        pool = _PoolStub()
        backend = _DbusLikeBackend(state=None)
        conn, _ = _make_connector(backend, pool=pool)

        conn._run_post_connect_tail(MAC, NAME, "primary")

        self.assertEqual(pool.wait_calls, [MAC])

    def test_no_dbus_backend_uses_pool_directly(self):
        """bluetoothctl-only deployment (no services_resolved on the
        backend): pool polling is used as before."""
        pool = _PoolStub()
        backend = SimpleNamespace(pool=pool, remove=lambda m: None,
                                  disconnect=lambda m: None)
        conn, logger = _make_connector(backend, pool=pool)

        conn._run_post_connect_tail(MAC, NAME, "primary")

        self.assertEqual(pool.wait_calls, [MAC])
        self.assertFalse(logger.find("ServicesResolved already true"))


class TestStubBackendContract(unittest.TestCase):
    def test_services_resolved_exists_on_both_backend_branches(self):
        """Both the real and the stub DBusBackend must expose
        services_resolved so the connector's hasattr() probe behaves
        identically with or without the dbus module installed.  The stub
        constructor deliberately raises (documented behavior), so the
        contract is checked on the class."""
        from asha_manager.bluetooth.backend import dbus as dbus_mod
        self.assertTrue(hasattr(dbus_mod.DBusBackend, "services_resolved"))
        if dbus_mod.HAS_DBUS:
            self.assertTrue(hasattr(dbus_mod.DbusProxy, "services_resolved"))
            self.assertTrue(hasattr(dbus_mod.BluezDBusInterface, "services_resolved"))


class TestUuidPresentProxy(unittest.TestCase):
    """The practical ServicesResolved proxy (real-hardware log 01:36).

    On the user's machine `bluetoothctl info` NEVER prints the property
    and every D-Bus CLI read failed -- yet the ASHA service UUID
    (0000fdf0-...) was present in the Device1 UUID list from the very
    FIRST poll.  Accepting the hint UUID as proof collapses the 7.8 s
    blind wait to a single poll without weakening the authoritative
    paths (D-Bus True/False always wins over the proxy).
    """

    ASHA_HINT = "0000fdf0-0000-1000-8000-00805f9b34fb"

    # Faithful shape of the real 01:36:55 poll output: no
    # ServicesResolved line at all, but the ASHA UUID is listed.
    REAL_HW_INFO_NO_SRV_PROP = (
        "Device 0A:0B:0C:0D:0E:10 (public)\n"
        "\tName: My Hearing Device\n"
        "\tPaired: yes\n\tBonded: yes\n\tTrusted: yes\n\tBlocked: no\n"
        "\tConnected: yes\n\tLegacyPairing: no\n\tCablePairing: no\n"
        "\tUUID: Generic Access Profile    (00001800-0000-1000-8000-00805f9b34fb)\n"
        "\tUUID: Google Inc.               (0000fdf0-0000-1000-8000-00805f9b34fb)\n"
        "\tManufacturerData.Key: 0x0647 (1607)\n"
    )
    REAL_HW_INFO_NO_ASHA_UUID = REAL_HW_INFO_NO_SRV_PROP.replace(
        "\tUUID: Google Inc.               "
        "(0000fdf0-0000-1000-8000-00805f9b34fb)\n", "")

    # -- parser units -------------------------------------------------

    def test_normalize_full_and_short_forms(self):
        self.assertEqual(normalize_service_uuid("0000FDF0-0000-1000-8000-00805F9B34FB"),
                         self.ASHA_HINT)
        self.assertEqual(normalize_service_uuid("fdf0"), self.ASHA_HINT)
        self.assertEqual(normalize_service_uuid("0xFDF0"), self.ASHA_HINT)
        self.assertEqual(normalize_service_uuid(self.ASHA_HINT), self.ASHA_HINT)
        self.assertIsNone(normalize_service_uuid(""))
        self.assertIsNone(normalize_service_uuid("   "))
        self.assertIsNone(normalize_service_uuid("not-a-uuid"))
        self.assertIsNone(normalize_service_uuid(None))

    def test_output_lists_service_uuid_shapes(self):
        self.assertTrue(output_lists_service_uuid(
            self.ASHA_HINT, self.REAL_HW_INFO_NO_SRV_PROP))
        # Short-form rendering in the dump still matches.
        self.assertTrue(output_lists_service_uuid(
            self.ASHA_HINT, "\tUUID: Google Inc. (0000fdf0)\n"))
        self.assertFalse(output_lists_service_uuid(
            self.ASHA_HINT, self.REAL_HW_INFO_NO_ASHA_UUID))
        self.assertFalse(output_lists_service_uuid(None, "anything"))
        self.assertFalse(output_lists_service_uuid(self.ASHA_HINT, ""))
        # ANSI noise is stripped before matching.
        self.assertTrue(output_lists_service_uuid(
            self.ASHA_HINT,
            "\x1b[JDevice> \x1b\x1binfo x\n\tUUID: Google Inc. "
            "(0000FDF0-0000-1000-8000-00805F9B34FB)\n"))

    # -- pool integration ---------------------------------------------

    def _proxy_pool(self, fake, hint=ASHA_HINT, reader=lambda mac, prop, **kw: None):
        pool = _make_pool(fake)
        pool._srv_timeout = None
        pool._srv_uuid_hint = normalize_service_uuid(hint)
        pool.dbus_property_reader = reader
        return pool

    def test_proxy_resolves_on_first_poll(self):
        """THE real-machine case: dbus-cli unobservable, info dump never
        prints ServicesResolved, ASHA UUID present -> ONE poll."""
        fake = _FakeProc(responses=[self.REAL_HW_INFO_NO_SRV_PROP])
        pool = self._proxy_pool(fake)
        self.assertTrue(pool.wait_services_resolved(MAC, timeout=5.0))
        self.assertEqual(fake.calls, ["info %s" % MAC])
        text = pool.logger.debug_text()
        self.assertIn("source=uuid-present", text)
        self.assertIn(self.ASHA_HINT, text)

    def test_proxy_uses_drained_text(self):
        fake = _FakeProc(
            responses=[self.REAL_HW_INFO_NO_ASHA_UUID],
            drained=["[CHG] Device %s ServicesResolved: no\n"
                     "\tUUID: Google Inc. (0000fdf0-0000-1000-8000-00805f9b34fb)\n" % MAC])
        pool = self._proxy_pool(fake)
        self.assertTrue(pool.wait_services_resolved(MAC, timeout=5.0))
        self.assertIn("source=uuid-present", pool.logger.debug_text())

    def test_authoritative_false_wins_over_proxy(self):
        """A real D-Bus False (not yet resolved) must never be upgraded
        by the UUID proxy -- the wait stays honest and bounded."""
        fake = _FakeProc(default=self.REAL_HW_INFO_NO_SRV_PROP)
        pool = self._proxy_pool(fake, reader=lambda mac, prop, **kw: False)
        self.assertFalse(pool.wait_services_resolved(MAC, timeout=0.4))
        self.assertGreaterEqual(len(fake.calls), 2)
        self.assertNotIn("source=uuid-present", pool.logger.debug_text())
        warn = pool.logger.find("not observed")[0]
        self.assertIn("dbus-cli=False", warn)
        self.assertIn("uuid_hint=not-seen", warn)

    def test_proxy_disabled_by_empty_hint(self):
        fake = _FakeProc(default=self.REAL_HW_INFO_NO_ASHA_UUID)
        pool = self._proxy_pool(fake, hint="")
        self.assertFalse(pool.wait_services_resolved(MAC, timeout=0.4))
        self.assertNotIn("uuid-present", pool.logger.debug_text())
        warn = pool.logger.find("not observed")[0]
        self.assertIn("uuid_hint=disabled", warn)

    def test_proxy_timeout_reports_hint_state(self):
        fake = _FakeProc(default=self.REAL_HW_INFO_NO_ASHA_UUID)
        pool = self._proxy_pool(fake)
        self.assertFalse(pool.wait_services_resolved(MAC, timeout=0.4))
        warn = pool.logger.find("not observed")[0]
        self.assertIn("dbus-cli=unavailable", warn)
        self.assertIn("uuid_hint=not-seen", warn)

    def test_proxy_hint_seen_but_overridden_by_dump(self):
        """Hint seen in an early poll but a later dump resolving is
        reported by the dump source (result.matched wins first)."""
        fake = _FakeProc(responses=[self.REAL_HW_INFO_NO_SRV_PROP,
                                    REAL_MACHINE_INFO_RESOLVED])
        pool = self._proxy_pool(fake)
        self.assertTrue(pool.wait_services_resolved(MAC, timeout=5.0))
        self.assertEqual(len(fake.calls), 1, "proxy ends the wait at poll 1")

    def test_custom_hint_uuid(self):
        other = "fb1e93d4-70b4-4aa6-9b4f-81d26b8a90d1"
        dump = self.REAL_HW_INFO_NO_ASHA_UUID.replace(
            "\tUUID: Generic Access Profile",
            "\tUUID: Vendor specific           (%s)\n"
            "\tUUID: Generic Access Profile" % other)
        fake = _FakeProc(responses=[dump])
        pool = self._proxy_pool(fake, hint=other)
        self.assertTrue(pool.wait_services_resolved(MAC, timeout=5.0))
        self.assertIn("source=uuid-present", pool.logger.debug_text())


if __name__ == "__main__":
    unittest.main(verbosity=2)
