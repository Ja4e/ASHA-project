
#!/usr/bin/env python3
"""B3 regression: bounded diagnostic/lifecycle state.

Three structures used to retain one entry per MAC forever, which is
unbounded under rotating BLE RPAs:

  * ConnectTracer._episodes / ._states   (B3-A)
  * ConnectionMonitor._last_check        (B3-B)
  * BluezDBusInterface._path_miss_log    (B3-C)

These tests pin the lifecycle-correct cleanup semantics:

  1. state is retained while legitimately active (in-flight attempt,
     live CONNECTED session, connected device, fresh rate-limit entry);
  2. stale entries are eventually removed (activity/lifecycle semantics,
     never arbitrary size caps);
  3. removing one device/path never removes another;
  4. repeated MAC churn leaves the structures O(active), independent of
     the number of distinct MACs ever seen.

All retention windows are injected small (stale_after / check_ttl /
DBUS.PATH_MISS_LOG_INTERVAL), so no test sleeps anywhere near a real
retention period.  The tracer sweep is driven through the public match()
path (the production growth point); the monitor runs its real loop
thread with tiny injected sleeps; the dbus tests build the interface via
__new__ + injected attributes (the repository's established pattern)
after installing the shared dbus/gi stubs -- no real D-Bus anywhere.
"""

import importlib
import os
import re
import sys
import time
import unittest
from types import SimpleNamespace

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from asha_manager.bluetooth.connect_trace import (  # noqa: E402
    CONNECTED, CONNECTING, QUEUED, ConnectTracer,
)
from asha_manager.config.settings import (  # noqa: E402
    ConnectionMonitorSettings, ScannerSettings,
)

MAC = "0A:0B:0C:0D:0E:1D"
MAC2 = "0A:0B:0C:0D:0E:1E"
MAC3 = "0A:0B:0C:0D:0E:1F"
MAC4 = "0A:0B:0C:0D:0E:20"
NAME = "AudioStream Adapter"


class _Logger:
    def __init__(self):
        self.records = []

    def _rec(self, level, msg, *args):
        self.records.append((level, msg % args if args else msg))

    def debug(self, msg, *args):
        self._rec("DEBUG", msg, *args)

    def info(self, msg, *args):
        self._rec("INFO", msg, *args)

    def warning(self, msg, *args):
        self._rec("WARNING", msg, *args)

    def error(self, msg, *args):
        self._rec("ERROR", msg, *args)

    def find(self, needle):
        return [m for _, m in self.records if needle in m]


def _wait_until(pred, timeout=3.0, interval=0.005):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if pred():
            return True
        time.sleep(interval)
    return pred()


def _rpa(i):
    """Deterministic distinct MAC for churn tests (rotating-RPA model)."""
    return "7C:5C:F8:9E:%02X:%02X" % (i >> 8, i & 0xFF)


# ---------------------------------------------------------------------------
# ConnectTracer._episodes / ._states
# ---------------------------------------------------------------------------


class TestConnectTracerBoundedState(unittest.TestCase):
    STALE = 0.05

    def _tracer(self):
        return ConnectTracer(_Logger(), stale_after=self.STALE)

    def test_1_active_states_survive_sweep(self):
        """QUEUED/CONNECTING states of attempts that are still producing
        events survive a sweep triggered by another mac's MATCH; a stale
        control mac proves the sweep actually ran."""
        t = self._tracer()
        t.match(MAC)                    # QUEUED (dispatch imminent)
        t.match(MAC2)
        t.process_spawn(MAC2)           # CONNECTING
        t.match(MAC4)                   # control: FAILED, will get no events
        t.result(MAC4, False)
        time.sleep(self.STALE * 2)
        # The still-active attempts keep emitting stage events (scanner
        # SUBMITs the queued dispatch; the connecting subprocess returns):
        t.submit(MAC)
        t.process_return(MAC2)
        t.match(MAC3)                   # third mac's MATCH drives the sweep
        self.assertEqual(t.get_state(MAC), QUEUED,
                         "active QUEUED must survive the sweep")
        self.assertEqual(t.get_state(MAC2), CONNECTING,
                         "active CONNECTING must survive the sweep")
        self.assertIn(MAC, t._episodes)
        self.assertIn(MAC2, t._episodes)
        self.assertIsNone(t.get_state(MAC4),
                          "the inactive control mac must have been pruned, "
                          "proving the sweep ran")
        self.assertNotIn(MAC4, t._episodes)

    def test_2_connected_survives_age_sweep(self):
        """CONNECTED is never removed because of age: a live session can
        outlast any retention window.  Its episode (pure diagnostics,
        both summaries already logged) does age out."""
        t = self._tracer()
        t.match(MAC)
        t.result(MAC, True)
        time.sleep(self.STALE * 2)
        t.match(MAC2)                   # sweep
        self.assertEqual(t.get_state(MAC), CONNECTED,
                         "CONNECTED must NOT be pruned by age")
        self.assertNotIn(MAC, t._episodes,
                         "the consumed episode diagnostics may be pruned")
        self.assertEqual(t.get_state(MAC2), QUEUED)

    def test_3_failed_and_cancelled_pruned_after_quiet_window(self):
        """FAILED / CANCELLED have no behavioral reader; once their
        episode is quiet past stale_after they are pruned by the next
        MATCH-driven sweep."""
        t = self._tracer()
        t.match(MAC)
        t.result(MAC, False)            # FAILED
        t.match(MAC2)
        t.cancelled(MAC2, reason="obsolete alternate")  # CANCELLED
        time.sleep(self.STALE * 2)
        t.match(MAC3)                   # sweep
        self.assertIsNone(t.get_state(MAC))
        self.assertIsNone(t.get_state(MAC2))
        self.assertNotIn(MAC, t._episodes)
        self.assertNotIn(MAC2, t._episodes)
        self.assertEqual(t.get_state(MAC3), QUEUED)
        self.assertIn(MAC3, t._episodes)

    def test_4_forget_removes_state_and_episode_idempotently(self):
        t = self._tracer()
        t.match(MAC)
        t.result(MAC, True)             # CONNECTED + episode
        t.forget(MAC)
        self.assertIsNone(t.get_state(MAC))
        self.assertNotIn(MAC, t._episodes)
        t.forget(MAC)                   # idempotent; must not raise
        self.assertIsNone(t.get_state(MAC))
        self.assertNotIn(MAC, t._episodes)

    def test_5_forget_isolated_to_one_mac(self):
        t = self._tracer()
        for m in (MAC, MAC2):
            t.match(m)
            t.result(m, True)
        t.forget(MAC)
        self.assertIsNone(t.get_state(MAC))
        self.assertEqual(t.get_state(MAC2), CONNECTED,
                         "device B's state must survive A's forget")
        self.assertIn(MAC2, t._episodes)

    def test_6_rpa_churn_bounded(self):
        """200 distinct RPAs each match+fail; after one quiet window a
        single sweep collapses both maps to O(active), independent of the
        churn count.  A live device's CONNECTED state survives the whole
        churn."""
        t = self._tracer()
        t.match(MAC)
        t.result(MAC, True)             # live device, connected throughout
        for i in range(200):
            m = _rpa(i)
            t.match(m)
            t.result(m, False)
        self.assertEqual(t.get_state(MAC), CONNECTED)
        time.sleep(self.STALE * 2)
        t.match(MAC2)                   # one fresh MATCH drives the sweep
        self.assertEqual(len(t._episodes), 1,
                         "episodes must collapse to just the fresh mac")
        self.assertEqual(set(t._states), {MAC, MAC2},
                         "states must collapse to live CONNECTED + fresh QUEUED")
        self.assertEqual(t.get_state(MAC), CONNECTED)

    def test_7_scanner_get_state_contract_for_live_devices(self):
        """The scanner's get_state-based dispatch gates (scanner.py
        _maybe_dispatch) behave identically around B3 cleanup:
        CONNECTED+live is still rejected as 'already connected' after a
        sweep; after forget() the same mac is no longer gated by the
        tracer state (falls through to the processed-set dedup); an
        in-flight mac is still rejected as 'attempt in flight'."""
        from asha_manager.bluetooth.scanner import BluetoothScanner
        from asha_manager.config.defaults import DEFAULTS

        logger = _Logger()
        # One shared logger for tracer AND scanner: tracer.rejected() logs
        # to the tracer's own logger, scanner gates log to the scanner's.
        t = ConnectTracer(logger, stale_after=self.STALE)
        scan_ctx = SimpleNamespace(
            event_bus=None,
            re_new=re.compile(DEFAULTS["REGEX"]["NEW_PATTERN"]),
            re_chg=re.compile(DEFAULTS["REGEX"]["CHG_PATTERN"]),
            re_device=re.compile(DEFAULTS["REGEX"]["DEVICE_PATTERN"]),
        )
        scanner_settings = ScannerSettings(
            dbus_poll_interval=0.05, scan_command="scan on", restart_delay=0.05,
            processed_ttl=0.0, connect_worker_pool_size=2, use_dbus=False,
            bluetoothctl_cmd=["/nonexistent/bluetoothctl"], max_processed_size=1000,
            join_timeout=2.0, select_timeout=0.05, read_buf_size=4096,
            proc_wait_timeout=1.0, poll_interval=0.05,
        )

        class _EnumBackend:
            def scan_devices(self):
                return {}

        scanner = BluetoothScanner(
            scanner_settings, scan_ctx, _EnumBackend(), [NAME], [], logger,
            tracer=t, is_connected=lambda mac: True,
        )
        # Success never releases the processed entry (PROCESSED_TTL=0):
        # after forget() the dispatch must be stopped HERE, deterministically.
        scanner._processed[MAC] = time.monotonic()

        t.match(MAC)
        t.result(MAC, True)             # CONNECTED
        time.sleep(self.STALE * 2)
        t.match(MAC2)                   # sweep: CONNECTED survives (test_2)
        scanner._maybe_dispatch(MAC, NAME)
        self.assertTrue(logger.find("already connected"),
                        "live CONNECTED must still be rejected as "
                        "'already connected' after a sweep")
        self.assertEqual(t.get_state(MAC), CONNECTED)

        t.forget(MAC)                   # device disconnected (manager hook)
        scanner._maybe_dispatch(MAC, NAME)
        self.assertTrue(
            any("deduplicated" in m for m in logger.find(MAC)),
            "after forget() the CONNECTED gate must no longer block "
            "redispatch: the mac falls through to the processed-set dedup")

        scanner._maybe_dispatch(MAC2, NAME)
        self.assertTrue(
            any("already queued" in m for m in logger.find(MAC2)),
            "in-flight QUEUED must still be rejected as 'attempt in flight'")


# ---------------------------------------------------------------------------
# ConnectionMonitor._last_check
# ---------------------------------------------------------------------------


class _StubDeviceManager:
    def __init__(self, devices=None):
        self.devices = list(devices or [])   # list of (mac, name, dtype)
        self.removed = []

    def list_connected(self):
        return list(self.devices)

    def remove(self, mac):
        self.removed.append(mac)
        self.devices = [d for d in self.devices if d[0] != mac]

    def primary_count(self):
        return sum(1 for d in self.devices if d[2] == "primary")

    def secondary_count(self):
        return sum(1 for d in self.devices if d[2] == "secondary")


class _StubBackend:
    def __init__(self, connected=()):
        self.connected = set(connected)
        self.calls = {}

    def is_connected(self, mac):
        self.calls[mac] = self.calls.get(mac, 0) + 1
        return mac in self.connected


class _StubEventBus:
    def __init__(self):
        self.events = []

    def publish(self, event):
        self.events.append(event)


class TestConnectionMonitorLastCheck(unittest.TestCase):
    CHECK_TTL = 0.05

    def _monitor(self, dm, backend, bus, logger=None):
        from asha_manager.bluetooth.connection_monitor import ConnectionMonitor
        settings = ConnectionMonitorSettings(
            active_sleep=0.005, idle_sleep=0.005,
            check_ttl=self.CHECK_TTL, join_timeout=1.0,
        )
        mon = ConnectionMonitor(
            settings, backend, dm, bus, logger or _Logger())
        mon.start()
        self.addCleanup(mon.stop)
        return mon

    def test_1_connected_device_retained(self):
        dm = _StubDeviceManager([(MAC, NAME, "primary")])
        mon = self._monitor(dm, _StubBackend({MAC}), _StubEventBus())
        self.assertTrue(
            _wait_until(lambda: MAC in mon._last_check),
            "a listed, verified-connected device must appear in _last_check")
        self.assertGreater(mon._last_check[MAC], 0)

    def test_2_externally_removed_device_pruned(self):
        """A mac removed through a lifecycle path this monitor does not
        own (clear_all / manual remove / replace-on-connect) is dropped
        from _last_check by the list_connected reconciliation."""
        dm = _StubDeviceManager()
        mon = self._monitor(dm, _StubBackend(), _StubEventBus())
        mon._last_check[MAC] = time.monotonic()   # simulated leak entry
        self.assertTrue(
            _wait_until(lambda: MAC not in mon._last_check),
            "an entry for a mac absent from list_connected must be pruned")

    def test_3_removal_isolated_to_one_device(self):
        dm = _StubDeviceManager([(MAC2, NAME, "primary")])
        mon = self._monitor(dm, _StubBackend({MAC2}), _StubEventBus())
        mon._last_check[MAC] = time.monotonic()   # A: externally removed
        self.assertTrue(
            _wait_until(lambda: MAC not in mon._last_check))
        self.assertIn(MAC2, mon._last_check,
                      "device B (still connected) must keep its entry")

    def test_4_returning_device_gets_fresh_check(self):
        dm = _StubDeviceManager([(MAC, NAME, "primary")])
        backend = _StubBackend({MAC})
        mon = self._monitor(dm, backend, _StubEventBus())
        self.assertTrue(_wait_until(
            lambda: MAC in mon._last_check and backend.calls.get(MAC, 0) >= 1))
        dm.devices = []                            # disappears externally
        self.assertTrue(_wait_until(lambda: MAC not in mon._last_check))
        dm.devices = [(MAC, NAME, "primary")]      # returns
        self.assertTrue(
            _wait_until(lambda: backend.calls.get(MAC, 0) >= 2),
            "a returning device whose stale entry was reconciled away must "
            "receive an immediate fresh is_connected verification")
        self.assertIn(MAC, mon._last_check)

    def test_5_loss_detection_unchanged(self):
        """The existing loss path is pinned end-to-end through the
        reconciled loop: double-check, device_manager.remove,
        DeviceDisconnected publication (mac/name/dtype) and the
        _last_check pop all behave exactly as before."""
        from asha_manager.core.events import DeviceDisconnected
        dm = _StubDeviceManager([(MAC, NAME, "primary")])
        backend = _StubBackend()                   # is_connected -> False
        bus = _StubEventBus()
        mon = self._monitor(dm, backend, bus)
        self.assertTrue(_wait_until(lambda: bool(bus.events)))
        self.assertEqual(dm.removed, [MAC])
        self.assertEqual(len(bus.events), 1)
        event = bus.events[0]
        self.assertIsInstance(event, DeviceDisconnected)
        self.assertEqual(event.mac, MAC)
        self.assertEqual(event.device_name, NAME)
        self.assertEqual(event.dtype, "primary")
        self.assertEqual(backend.calls.get(MAC), 2,
                         "the double-check (recheck after first miss) must "
                         "be preserved")
        self.assertNotIn(MAC, mon._last_check)


# ---------------------------------------------------------------------------
# BluezDBusInterface._path_miss_log
# ---------------------------------------------------------------------------


class TestPathMissLogBounded(unittest.TestCase):
    INTERVAL = 0.05

    @classmethod
    def setUpClass(cls):
        from _bluez_stub import (
            _install_dbus_stub, _install_gi_stub, _remove_gi_stub,
        )
        cls._remove_gi_stub = _remove_gi_stub
        cls._gi_names = None
        cls._mod = None
        cls._dbus_names = _install_dbus_stub()
        cls.addClassCleanup(cls._restore_test_modules)
        cls._gi_names = _install_gi_stub()
        import asha_manager.bluetooth.backend.dbus as mod
        cls._mod = mod
        cls._iface_cls = importlib.reload(mod).BluezDBusInterface

    @classmethod
    def _restore_test_modules(cls):
        for name in cls._dbus_names:
            sys.modules.pop(name, None)
        if cls._gi_names is not None:
            cls._remove_gi_stub(cls._gi_names)
        if cls._mod is not None:
            importlib.reload(cls._mod)

    def _iface(self):
        # _log_path_miss touches exactly: _path_miss_log,
        # _path_miss_log_interval (getattr fallback to the class constant)
        # and logger.debug -- the repository's __new__ + injected-attrs
        # pattern; no bus, no worker, no config needed.
        iface = self._iface_cls.__new__(self._iface_cls)
        iface._path_miss_log = {}
        iface._path_miss_log_interval = self.INTERVAL
        iface.logger = _Logger()
        return iface

    def test_1_fresh_miss_rate_limited(self):
        iface = self._iface()
        iface._log_path_miss(MAC)
        ts = iface._path_miss_log[MAC.lower()]
        iface._log_path_miss(MAC)          # inside the interval window
        self.assertEqual(len(iface.logger.find("No org.bluez.Device1")), 1,
                         "a fresh entry must keep suppressing the repeat log")
        self.assertEqual(iface._path_miss_log[MAC.lower()], ts,
                         "the suppressed miss must not refresh the timestamp")

    def test_2_expired_entry_pruned_on_next_log_event(self):
        iface = self._iface()
        iface._log_path_miss(MAC)
        time.sleep(self.INTERVAL * 2)
        iface._log_path_miss(MAC2)
        self.assertEqual(set(iface._path_miss_log), {MAC2.lower()},
                         "the expired mac's entry must be pruned when the "
                         "next log event sweeps")

    def test_3_expired_miss_logs_again(self):
        """Equivalence proof: an expired entry behaves exactly like
        absence -- the next miss logs again (it would have anyway) and
        records the new timestamp."""
        iface = self._iface()
        iface._log_path_miss(MAC)
        first = iface._path_miss_log[MAC.lower()]
        time.sleep(self.INTERVAL * 2)
        iface._log_path_miss(MAC)
        self.assertEqual(len(iface.logger.find("No org.bluez.Device1")), 2,
                         "an expired entry must not suppress the new log")
        self.assertGreaterEqual(iface._path_miss_log[MAC.lower()], first)

    def test_4_a_expiry_does_not_remove_fresh_b(self):
        iface = self._iface()
        iface._log_path_miss(MAC)
        time.sleep(self.INTERVAL * 2)
        iface._log_path_miss(MAC2)         # sweep: A expired, B fresh
        self.assertNotIn(MAC.lower(), iface._path_miss_log)
        ts_b = iface._path_miss_log[MAC2.lower()]
        iface._log_path_miss(MAC2)         # B still inside its window
        self.assertIn(MAC2.lower(), iface._path_miss_log,
                      "B's fresh entry must survive A's expiry sweep")
        self.assertEqual(iface._path_miss_log[MAC2.lower()], ts_b)
        self.assertEqual(len(iface.logger.find("No org.bluez.Device1")), 2,
                         "A logged once, B logged once, B's repeat suppressed")

    def test_5_mac_churn_bounded(self):
        """300 distinct RPAs missing within one window are recorded; after
        the window passes a single log event collapses the map to the
        fresh entry -- size independent of the churn count."""
        iface = self._iface()
        for i in range(300):
            iface._log_path_miss(_rpa(i))
        self.assertEqual(len(iface._path_miss_log), 300,
                         "all fresh entries are legitimately retained within "
                         "the window")
        time.sleep(self.INTERVAL * 2)
        iface._log_path_miss(MAC)
        self.assertEqual(set(iface._path_miss_log), {MAC.lower()},
                         "the whole churn generation must age out")


if __name__ == "__main__":
    unittest.main(verbosity=2)
