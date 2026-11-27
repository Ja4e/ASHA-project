#!/usr/bin/env python3
"""Focused tests for stale/failing Bluetooth candidate handling.

The 2026-09-22 production run dispatched 0A:0B:0C:0D:0E:10 (stale /
unpaired hearing aid) in parallel with 0A:0B:0C:0D:0E:29 (the adapter
that actually connected).  The 60:C0 30 s timeout did NOT gate the
40:BC post-connect/ASHA path, but it did occupy a connect-pool worker,
emit a misleading 'retry eligible' rediscovery one second after the
first failure, and keep a bluetoothctl client alive until the slot
expired.

These tests pin the narrow fix:

  A  a failed MAC enters cooldown; rediscovery during cooldown does
     not start another connection; a different MAC still dispatches
     and completes independently.
  B  PRIMARY_ONLY + a successful primary suppresses an in-flight
     alternate (queued cancel, result ignored, subprocess killed,
     no post-connect).
  C  the successful primary's post-connect / ASHA start does not wait
     for the alternate's timeout.
  D  D-Bus path resolution matches Device1.Address, never the object-
     path suffix (including the dummy 40:BC suffix / 63:DD reject).
  E  client-side bluetoothctl timeout + Connected=false / device
     unavailable is a definitive failure: cooldown, no immediate retry.

No test sleeps for the production 30 s budget.
"""
import os
import sys
import threading
import time
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from asha_manager.bluetooth import connector as connector_mod
from asha_manager.bluetooth.connect_trace import CONNECTED, FAILED, ConnectTracer
from asha_manager.bluetooth.dbus_property import _path_from_managed_objects
from test_connect_dedup_and_trace import (  # noqa: E402
    NAME, SUCCESS_OUTPUT, _Logger, _ScriptedBackend, _make_connector,
)
from test_connect_success_validation import (  # noqa: E402
    _SlotTrackingDeviceManager, _hermetic_dbus_reader,
)
from test_scanner_dispatch_state import (  # noqa: E402
    _Logger as _ScanLogger, _make_scanner,
)

STALE_MAC = "0A:0B:0C:0D:0E:10"  # == MAC
PRIMARY_MAC = "0A:0B:0C:0D:0E:29"
PRIMARY_NAME = "AudioStream Adapter"
COOLDOWN = 5.0
NOT_AVAILABLE = "Device %s not available" % STALE_MAC


class _TypedDeviceManager(_SlotTrackingDeviceManager):
    """Slot-tracking DM that also records dtype so PRIMARY_ONLY
    suppression can see list_connected() / primary_count()."""

    def __init__(self, max_devices=4):
        super().__init__(max_devices=max_devices)
        self._dtypes = {}
        self._names = {}

    def add(self, mac, name, dtype, default_vol, reserved=False):
        with self._lock:
            if reserved:
                self._pending.discard(mac)
            self._connected.add(mac)
            self._dtypes[mac] = dtype
            self._names[mac] = name

    def list_connected(self):
        with self._lock:
            return [(m, self._names.get(m, ""), self._dtypes.get(m, "primary"))
                    for m in self._connected]

    def primary_count(self):
        with self._lock:
            return sum(1 for d in self._dtypes.values() if d == "primary")

    def get_device_type(self, mac):
        with self._lock:
            return self._dtypes.get(mac)


class _PerMacBackend:
    """Route connect/info by MAC to a per-mac _ScriptedBackend."""

    def __init__(self, by_mac):
        self.by_mac = {k.upper(): v for k, v in by_mac.items()}
        self.connect_calls = []
        self.info_calls = []
        self.disconnects = []

    def _inner(self, mac):
        return self.by_mac.get((mac or "").upper())

    def cmd(self, cmd, ttl=None, timeout=None, cmd_settings=None):
        args = [str(c) for c in cmd]
        mac = args[2] if len(args) > 2 else ""
        inner = self._inner(mac)
        if inner is None:
            return ""
        if len(args) >= 2 and args[1] == "connect":
            self.connect_calls.append(mac)
        elif len(args) >= 2 and args[1] == "info":
            self.info_calls.append(mac)
        return inner.cmd(cmd, ttl=ttl, timeout=timeout, cmd_settings=cmd_settings)

    def is_connected(self, mac):
        return False

    def remove(self, mac):
        pass

    def disconnect(self, mac):
        self.disconnects.append(mac)


class _FakeProc:
    def __init__(self):
        self.terminated = False
        self.killed = False

    def poll(self):
        return 0 if (self.terminated or self.killed) else None

    def terminate(self):
        self.terminated = True

    def kill(self):
        self.killed = True

    def wait(self, timeout=None):
        return 0


def _connector_with(backend, tracer=None, device_manager=None, logger=None,
                    mode_override=None, primary_devices=None, **overrides):
    restore = _hermetic_dbus_reader()
    conn, mgr, logger = _make_connector(
        backend, tracer=tracer, logger=logger, **overrides)
    conn.backend = backend
    if device_manager is not None:
        conn.device_manager = device_manager
    if mode_override is not None:
        conn._context.mode_override = mode_override
    if primary_devices is not None:
        conn._primary_devices = list(primary_devices)
    return conn, mgr, logger, restore


class _StaleBase(unittest.TestCase):
    def setUp(self):
        from asha_manager.process import cached_cmd as real
        self.addCleanup(setattr, connector_mod, "cached_cmd", real)
        self.addCleanup(_hermetic_dbus_reader())


class TestA_FailedMacCooldown(_StaleBase):
    """Test A: failed MAC cooldown + independent other-MAC success."""

    def test_failed_mac_cools_down_other_mac_still_dispatches(self):
        stale = _ScriptedBackend(
            connect_script=[""], info_script=["Connected: no"])
        good = _ScriptedBackend(
            connect_script=[SUCCESS_OUTPUT], info_script=["Connected: yes"])
        backend = _PerMacBackend({STALE_MAC: stale, PRIMARY_MAC: good})
        tracer = ConnectTracer(_Logger())
        dm = _TypedDeviceManager()
        conn, mgr, logger, _ = _connector_with(
            backend, tracer=tracer, device_manager=dm,
            connect_failure_cooldown=COOLDOWN, connect_max_retries=1,
            primary_devices=[NAME, PRIMARY_NAME])
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        self.assertFalse(conn.handle_device_found(STALE_MAC, NAME))
        self.assertGreater(conn.connect_failure_cooldown_remaining(STALE_MAC), 0.0)
        stale_spawns = len(stale.connect_calls)

        # Rediscovery of the cooling MAC must not start another connect.
        self.assertFalse(conn.handle_device_found(STALE_MAC, NAME))
        self.assertEqual(len(stale.connect_calls), stale_spawns)

        scan_logger = _ScanLogger()
        scanner = _make_scanner(tracer, is_connected=dm.is_connected,
                                logger=scan_logger)
        scanner.set_cooldown_check(conn.connect_failure_cooldown_remaining)
        tracer.set_state(STALE_MAC, FAILED)
        scanner._maybe_dispatch(STALE_MAC, NAME)
        self.assertEqual(scanner._connect_pool.submitted, [])
        self.assertFalse(scan_logger.find("retry eligible"),
                         "a cooling mac must not be logged as retry eligible")

        # The other MAC still dispatches and completes independently.
        self.assertTrue(conn.handle_device_found(PRIMARY_MAC, PRIMARY_NAME))
        self.assertEqual(tracer.get_state(PRIMARY_MAC), CONNECTED)
        self.assertTrue(dm.is_connected(PRIMARY_MAC))
        self.assertFalse(dm.is_connected(STALE_MAC))


class TestB_PrimarySuppressesAlternate(_StaleBase):
    """Test B: PRIMARY_ONLY primary suppresses an in-flight alternate."""

    def test_primary_success_cancels_alternate(self):
        release = threading.Event()

        def hang():
            release.wait(timeout=4.0)
            return ""

        stale = _ScriptedBackend(connect_script=[hang], info_script=["Connected: no"])
        good = _ScriptedBackend(
            connect_script=[SUCCESS_OUTPUT], info_script=["Connected: yes"])
        backend = _PerMacBackend({STALE_MAC: stale, PRIMARY_MAC: good})
        tracer = ConnectTracer(_Logger())
        dm = _TypedDeviceManager()
        asha_starts = []

        class _Asha:
            def start(self):
                asha_starts.append(time.monotonic())
                return (99, None, -1, False)

        conn, mgr, logger, _ = _connector_with(
            backend, tracer=tracer, device_manager=dm,
            connect_failure_cooldown=COOLDOWN, connect_max_retries=1,
            connect_attempt_timeout=3.0, retry_delay=0.01,
            mode_override="primary_only",
            primary_devices=[NAME, PRIMARY_NAME])
        conn._asha_proc = _Asha()
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)
        self.addCleanup(release.set)

        fake_proc = _FakeProc()
        alt_done = threading.Event()
        alt_result = []

        def run_alt():
            conn._connect_procs[STALE_MAC.lower()] = fake_proc
            alt_result.append(conn.handle_device_found(STALE_MAC, NAME))
            alt_done.set()

        t = threading.Thread(target=run_alt)
        t.start()
        # Wait until the alternate has the attempt guard / is in connect.
        deadline = time.monotonic() + 2.0
        while time.monotonic() < deadline and not stale.connect_calls:
            time.sleep(0.01)
        self.assertTrue(stale.connect_calls, "alternate must have started connect")

        # Successful primary.  Must not wait on the alternate.
        t0 = time.monotonic()
        self.assertTrue(conn.handle_device_found(PRIMARY_MAC, PRIMARY_NAME))
        self.assertLess(time.monotonic() - t0, 1.5,
                        "primary connect must not wait for the hanging alternate")
        self.assertEqual(tracer.get_state(PRIMARY_MAC), CONNECTED)
        self.assertTrue(fake_proc.terminated or fake_proc.killed,
                        "alternate bluetoothctl subprocess must be terminated")

        # Alternate result is irrelevant: no session entry, no post-connect.
        release.set()
        t.join(timeout=3.0)
        self.assertTrue(alt_done.wait(timeout=1.0))
        self.assertFalse(alt_result[0],
                         "obsolete alternate must not report connected")
        self.assertFalse(dm.is_connected(STALE_MAC))
        # Primary post-connect still proceeds (ASHA start is for primary).
        deadline = time.monotonic() + 2.0
        while time.monotonic() < deadline and not asha_starts:
            time.sleep(0.02)
        self.assertTrue(asha_starts, "primary post-connect must still start ASHA")


class TestC_AshaStartupIndependence(_StaleBase):
    """Test C: primary post-connect/ASHA does not wait for alternate."""

    def test_primary_asha_starts_while_alternate_still_hangs(self):
        release = threading.Event()

        def hang():
            release.wait(timeout=4.0)
            return ""

        stale = _ScriptedBackend(connect_script=[hang], info_script=["Connected: no"])
        good = _ScriptedBackend(
            connect_script=[SUCCESS_OUTPUT], info_script=["Connected: yes"])
        backend = _PerMacBackend({STALE_MAC: stale, PRIMARY_MAC: good})
        tracer = ConnectTracer(_Logger())
        dm = _TypedDeviceManager()
        asha_at = []

        class _Asha:
            def start(self):
                asha_at.append(time.monotonic())
                return (7, None, -1, False)

        conn, mgr, logger, _ = _connector_with(
            backend, tracer=tracer, device_manager=dm,
            connect_failure_cooldown=COOLDOWN, connect_max_retries=1,
            connect_attempt_timeout=3.0, retry_delay=0.01,
            mode_override="primary_only",
            primary_devices=[NAME, PRIMARY_NAME])
        conn._asha_proc = _Asha()
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)
        self.addCleanup(release.set)

        alt_still_in_connect = threading.Event()

        def run_alt():
            def wrapping_hang():
                alt_still_in_connect.set()
                return hang()
            stale.connect_script = [wrapping_hang]
            conn.handle_device_found(STALE_MAC, NAME)

        t = threading.Thread(target=run_alt)
        t.start()
        self.assertTrue(alt_still_in_connect.wait(timeout=2.0))

        t0 = time.monotonic()
        self.assertTrue(conn.handle_device_found(PRIMARY_MAC, PRIMARY_NAME))
        deadline = time.monotonic() + 2.0
        while time.monotonic() < deadline and not asha_at:
            time.sleep(0.02)
        self.assertTrue(asha_at, "ASHA must start without waiting for the alternate")
        self.assertLess(time.monotonic() - t0, 1.5,
                        "ASHA start must not serialize behind the hanging alternate")
        self.assertTrue(alt_still_in_connect.is_set(),
                        "alternate must have entered connect before the primary succeeded")
        # Alternate finishing (or being cancelled) must not undo the primary.
        release.set()
        t.join(timeout=3.0)
        self.assertTrue(dm.is_connected(PRIMARY_MAC))
        self.assertEqual(tracer.get_state(PRIMARY_MAC), CONNECTED)
        self.assertTrue(conn.runtime.asha_started)


class TestD_ExactDbusPathMatching(unittest.TestCase):
    """Test D: Device1.Address is authoritative, path suffix is not."""

    def test_address_match_at_unrelated_path_suffix(self):
        path = "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_29"
        gmo = (
            'a{oa{sv}} 1\n'
            '"%s" 1\n'
            '  "org.bluez.Device1" 1\n'
            '    "Address" s "%s"\n' % (path, STALE_MAC)
        )
        self.assertEqual(_path_from_managed_objects(STALE_MAC, gmo), path)

    def test_suffix_of_other_device_is_not_accepted(self):
        path = "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_41"
        gmo = (
            'a{oa{sv}} 1\n'
            '"%s" 1\n'
            '  "org.bluez.Device1" 1\n'
            '    "Address" s "0A:0B:0C:0D:0E:41"\n' % path
        )
        self.assertIsNone(_path_from_managed_objects(STALE_MAC, gmo))


class TestE_ClientSideTimeout(_StaleBase):
    """Test E: client-side timeout + unavailable -> fail + cooldown."""

    def test_timeout_plus_unavailable_fails_and_cools_down(self):
        backend = _ScriptedBackend(
            connect_script=[None],  # client-side timeout
            info_script=[NOT_AVAILABLE],
        )
        tracer = ConnectTracer(_Logger())
        dm = _TypedDeviceManager()
        conn, mgr, logger, _ = _connector_with(
            backend, tracer=tracer, device_manager=dm,
            connect_failure_cooldown=COOLDOWN, connect_max_retries=2,
            connect_attempt_timeout=0.4, retry_delay=0.01)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        result = conn.handle_device_found(STALE_MAC, NAME)

        self.assertFalse(result)
        self.assertEqual(tracer.get_state(STALE_MAC), FAILED)
        self.assertEqual(
            len(backend.connect_calls), 1,
            "missing Device1 after client timeout must not retry inside "
            "the attempt: %r" % (backend.connect_calls,))
        self.assertGreater(conn.connect_failure_cooldown_remaining(STALE_MAC), 0.0)

        spawns = len(backend.connect_calls)
        self.assertFalse(conn.handle_device_found(STALE_MAC, NAME))
        self.assertEqual(len(backend.connect_calls), spawns,
                         "cooldown must block the immediate reconnect")


class TestF_PrimaryOnlySuppressionIsEpisodeScoped(_StaleBase):
    """Test F (A1): PRIMARY_ONLY suppression must not outlive the episode.

    suppress_obsolete_alternates() marks in-flight alternates obsolete
    when a primary connects.  Those marks used to live forever: after
    the primary disconnected, every later attempt for the marked MAC was
    still cancelled as "obsolete alternate; primary already selected" --
    even with no primary in the session -- permanently locking the MAC
    out of autonomous reconnection.

    Regression contract: when the primary disconnects (the
    BluetoothManager._on_device_disconnected hook calls
    connector.clear_obsolete_alternates()), the marks are dropped and
    the alternate's next rediscovery reaches the real connect path
    (here: a definitive failure with cooldown, NOT an obsolete-cancel).
    """

    def test_suppression_ends_when_primary_disconnects(self):
        release = threading.Event()

        def hang():
            release.wait(timeout=4.0)
            return ""

        stale = _ScriptedBackend(connect_script=[hang], info_script=["Connected: no"])
        good = _ScriptedBackend(
            connect_script=[SUCCESS_OUTPUT], info_script=["Connected: yes"])
        backend = _PerMacBackend({STALE_MAC: stale, PRIMARY_MAC: good})
        tracer = ConnectTracer(_Logger())
        dm = _TypedDeviceManager()
        conn, mgr, logger, _ = _connector_with(
            backend, tracer=tracer, device_manager=dm,
            connect_failure_cooldown=COOLDOWN, connect_max_retries=1,
            connect_attempt_timeout=3.0, retry_delay=0.01,
            mode_override="primary_only",
            primary_devices=[NAME, PRIMARY_NAME])
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)
        self.addCleanup(release.set)

        # Alternate in flight (holding the attempt guard inside connect).
        alt_done = threading.Event()

        def run_alt():
            conn.handle_device_found(STALE_MAC, NAME)
            alt_done.set()

        t = threading.Thread(target=run_alt)
        t.start()
        deadline = time.monotonic() + 2.0
        while time.monotonic() < deadline and not stale.connect_calls:
            time.sleep(0.01)
        self.assertTrue(stale.connect_calls, "alternate must have started connect")
        spawns_after_alt = len(stale.connect_calls)

        # Primary wins the episode: suppression must now be active.
        self.assertTrue(conn.handle_device_found(PRIMARY_MAC, PRIMARY_NAME))
        self.assertTrue(dm.is_connected(PRIMARY_MAC))
        self.assertTrue(
            conn._is_obsolete(STALE_MAC),
            "PRIMARY_ONLY success must mark the in-flight alternate obsolete")

        # The alternate's attempt unwinds as suppressed.
        release.set()
        self.assertTrue(alt_done.wait(timeout=3.0))
        t.join(timeout=3.0)

        # Primary disconnects (DeviceDisconnected removes the session
        # entry).  The obsolete mark is still set -- this is exactly the
        # poisoning window under test.
        dm.remove(PRIMARY_MAC)
        self.assertTrue(
            conn._is_obsolete(STALE_MAC),
            "suppression must still be marked while the episode has not been closed")

        # A fresh rediscovery in this window must NOT reach the connect
        # path (the obsolete gate blocks before the spawn) and must NOT
        # start a cooldown (a suppression is not a device failure).
        conn._clear_connect_failures(STALE_MAC)
        self.assertEqual(conn.connect_failure_cooldown_remaining(STALE_MAC), 0.0)
        self.assertFalse(conn.handle_device_found(STALE_MAC, NAME))
        self.assertEqual(
            len(stale.connect_calls), spawns_after_alt,
            "poisoned suppression must block the alternate before any spawn")

        # Episode end: exactly what BluetoothManager._on_device_disconnected
        # calls for a primary disconnect.
        conn.clear_obsolete_alternates()
        self.assertFalse(
            conn._is_obsolete(STALE_MAC),
            "clear_obsolete_alternates must end the suppression episode")

        # The alternate is a legitimate candidate again: the next
        # rediscovery reaches the REAL connect path.  Script a definitive
        # failure so the expected end state is FAILED + cooldown --
        # specifically not another obsolete-cancel.
        stale.connect_script = [""]
        stale.info_script = ["Connected: no"]
        self.assertFalse(conn.handle_device_found(STALE_MAC, NAME))
        self.assertEqual(
            len(stale.connect_calls), spawns_after_alt + 1,
            "after the episode ends the alternate must actually attempt "
            "a connect (exactly one new spawn)")
        self.assertEqual(tracer.get_state(STALE_MAC), FAILED)
        self.assertGreater(
            conn.connect_failure_cooldown_remaining(STALE_MAC), 0.0,
            "the fresh attempt's definitive failure must start the cooldown")

    def test_manager_clears_suppression_on_primary_disconnect(self):
        """Wiring check (house source-inspection style): the primary
        branch of the device-loss cleanup must end the suppression episode
        on the connector.  Retargeted (item 57, #21): the cleanup moved
        verbatim from BluetoothManager._on_device_disconnected into
        BluetoothManager.release_lost_device, which the disconnect
        handler calls first (and the ASHA-remove path now calls too)."""
        import inspect

        from asha_manager.bluetooth.manager import BluetoothManager

        handler = inspect.getsource(BluetoothManager._on_device_disconnected)
        self.assertIn(
            "self.release_lost_device(mac, name, dtype)", handler,
            "_on_device_disconnected must run the shared loss cleanup")
        src = inspect.getsource(BluetoothManager.release_lost_device)
        self.assertIn(
            'dtype == "primary"', src,
            "the loss cleanup must branch on the primary dtype")
        self.assertIn(
            "clear_obsolete_alternates", src,
            "the loss cleanup must end the PRIMARY_ONLY suppression "
            "episode when a primary disconnects")
        # The call site is defensive for minimal/test wiring without a
        # connector (same tolerance contract as _release_scanner_dedup).
        clear_idx = src.find("clear_obsolete = getattr(")
        self.assertGreaterEqual(
            clear_idx, 0,
            "the clear call must go through the minimal-wiring-safe getattr")
        self.assertIn(
            "callable(clear_obsolete)", src,
            "the clear must be guarded so managers without a connector "
            "(__new__-built harnesses, minimal wiring) never raise")


class TestScannerPrimarySuppress(unittest.TestCase):
    def test_selected_primary_blocks_alternate_dispatch(self):
        logger = _ScanLogger()
        tracer = ConnectTracer(logger)
        s = _make_scanner(tracer, is_connected=lambda m: m == PRIMARY_MAC,
                          logger=logger)
        s.set_selected_primary_check(lambda: PRIMARY_MAC)
        tracer.set_state(STALE_MAC, FAILED)

        s._maybe_dispatch(STALE_MAC, NAME)

        self.assertEqual(s._connect_pool.submitted, [])
        self.assertTrue(any(
            "primary already connected" in m for m in logger.find("REJECTED")))
        self.assertFalse(logger.find("retry eligible"))

    def test_selected_primary_still_allows_the_primary_mac(self):
        logger = _ScanLogger()
        tracer = ConnectTracer(logger)
        s = _make_scanner(tracer, is_connected=lambda m: False, logger=logger)
        s.set_selected_primary_check(lambda: None)

        s._maybe_dispatch(PRIMARY_MAC, PRIMARY_NAME)

        self.assertEqual(len(s._connect_pool.submitted), 1)


if __name__ == "__main__":
    unittest.main()
