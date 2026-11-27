#!/usr/bin/env python3
"""Regression tests for the 2026-09-21 connection-management incident.

Observed on real hardware: two stale-RPA candidates (0A:0B:0C:0D:0E:D6,
0A:0B:0C:0D:0E:B5) monopolised both device slots with ~31 s hung connect
attempts, so the actual hearing aid (0A:0B:0C:0D:0E:10) could only be
used after a MANUAL connection -- which the application then adopted
through its own no-op `bluetoothctl connect` (BlueZ returns instant
"Connection successful" for an already-connected device) and reported as
its own success.

Pinned here:

  T1  success-marker but BlueZ Connected=false  ->  NOT connected.
  T2  external/manual connection: before the attempt (adopted without a
      spawn) and while the attempt is in flight (deterministic, one
      spawn, no misattribution window).
  T3  device object disappears while connecting -> terminal state, slot
      released, no guaranteed-failure retries.
  T4  client-side timeout kills the underlying subprocess (no orphan
      bluetoothctl client still running).
  T5  a second top-level attempt cannot overlap an unresolved first one;
      daemon-side overlap surfaces as InProgress and is polled, not
      duplicated.
  T6  slots occupied by failed/stuck attempts are released and a newly
      discovered desired device can connect (no permanent starvation).

Test 7 (Address != object-path suffix, dev_0A_0B_0C_0D_0E_03) lives in
test_bluez_dbus_interface_paths.py alongside the original dev_66_... case.
"""
import os
import sys
import time
import unittest
from types import SimpleNamespace

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from asha_manager.bluetooth import connector as connector_mod
from asha_manager.bluetooth.connect_trace import CONNECTED, FAILED, ConnectTracer
from asha_manager.process import subprocess_cache
from test_connect_dedup_and_trace import (  # noqa: E402  (shared fakes)
    IN_PROGRESS_OUTPUT, MAC, NAME, SUCCESS_OUTPUT, _FakeDeviceManager,
    _Logger, _ScriptedBackend, _make_connector,
)

AID_MAC = "0A:0B:0C:0D:0E:10"
STALE_MAC_A = "0A:0B:0C:0D:0E:D6"
STALE_MAC_B = "0A:0B:0C:0D:0E:B5"


def _hermetic_dbus_reader():
    """Force connector._verify_connected onto the bluetoothctl-text
    fallback: the scripted backends drive `info` text, and a machine
    with a live system bus would otherwise answer the D-Bus Connected
    probe with real state instead of the scripted scenario."""
    real = connector_mod.read_device_property_bool
    connector_mod.read_device_property_bool = lambda *a, **k: None
    def _restore():
        connector_mod.read_device_property_bool = real
    return _restore


class _SlotTrackingDeviceManager(_FakeDeviceManager):
    """_FakeDeviceManager + real pending-slot accounting so the tests
    can assert slot release on every exit path."""

    def __init__(self, max_devices=2):
        super().__init__()
        self._pending = set()
        self.max_devices = max_devices

    def reserve_slot(self, mac, dtype):
        with self._lock:
            if mac in self._pending or mac in self._connected:
                return True
            if len(self._pending) + len(self._connected) >= self.max_devices:
                return False
            self._pending.add(mac)
            return True

    def release_slot(self, mac):
        with self._lock:
            self._pending.discard(mac)

    def add(self, mac, name, dtype, default_vol, reserved=False):
        with self._lock:
            if reserved:
                self._pending.discard(mac)
            self._connected.add(mac)

    def pending_count(self):
        with self._lock:
            return len(self._pending)


class _ExternalStateBackend(_ScriptedBackend):
    """Scripted backend whose BlueZ Connected state can be flipped
    "externally" (the manual connection) by the test."""

    def __init__(self, connect_script, external_connected=False):
        super().__init__(connect_script, info_script=[])
        self.external_connected = external_connected
        self.is_connected_calls = []

    def remove(self, mac):
        pass

    def disconnect(self, mac):
        pass

    def is_connected(self, mac):
        self.is_connected_calls.append(mac)
        return self.external_connected

    def cmd(self, cmd, ttl=None, timeout=None, cmd_settings=None):
        args = [str(c) for c in cmd]
        if len(args) >= 2 and args[1] == "info":
            self.info_calls.append(args[2] if len(args) > 2 else "")
            return "Connected: yes" if self.external_connected else "Connected: no"
        return super().cmd(cmd, ttl=ttl, timeout=timeout, cmd_settings=cmd_settings)


def _connector_with(backend, tracer=None, device_manager=None, logger=None,
                    **overrides):
    restore = _hermetic_dbus_reader()
    conn, mgr, logger = _make_connector(
        backend, tracer=tracer, logger=logger, **overrides)
    # _make_connector hardcodes its own backend stub (it only uses the
    # backend argument for the cached_cmd patch); give the connector the
    # REAL scripted backend so is_connected probes are exercised.
    conn.backend = backend
    if device_manager is not None:
        conn.device_manager = device_manager
    return conn, mgr, logger, restore


class Test1_SuccessMarkerRequiresBlueZConnected(unittest.TestCase):
    """A 'Connection successful' stdout marker with the device actually
    NOT connected must never end in the connected state."""

    def setUp(self):
        from asha_manager.process import cached_cmd as real
        self.addCleanup(setattr, connector_mod, "cached_cmd", real)
        self.addCleanup(_hermetic_dbus_reader())

    def test_success_marker_without_connected_is_failed(self):
        backend = _ScriptedBackend(
            connect_script=[SUCCESS_OUTPUT, SUCCESS_OUTPUT],
            info_script=["Connected: no"],  # BlueZ says: not connected
        )
        tracer = ConnectTracer(_Logger())
        dm = _SlotTrackingDeviceManager()
        conn, mgr, logger, _ = _connector_with(
            backend, tracer=tracer, device_manager=dm, connect_max_retries=2)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        result = conn.handle_device_found(MAC, NAME)

        self.assertFalse(result)
        self.assertEqual(tracer.get_state(MAC), FAILED,
                         "success-marker alone must never produce CONNECTED")
        self.assertEqual(len(backend.connect_calls), 2,
                         "the marker path retries only within the attempt budget")
        self.assertFalse(dm.is_connected(MAC), "session must not track the device")
        self.assertEqual(dm.pending_count(), 0, "slot must be released on failure")

    def test_success_marker_with_connected_is_connected(self):
        backend = _ScriptedBackend(
            connect_script=[SUCCESS_OUTPUT],
            info_script=["Connected: yes"],
        )
        tracer = ConnectTracer(_Logger())
        conn, mgr, logger, _ = _connector_with(backend, tracer=tracer, connect_max_retries=1)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        result = conn.handle_device_found(MAC, NAME)

        self.assertTrue(result)
        self.assertEqual(tracer.get_state(MAC), CONNECTED)


class Test2_ExternalConnectionHandling(unittest.TestCase):
    """Manual/external connections must be handled deterministically and
    must never be claimed as this application's own successful connect."""

    def setUp(self):
        from asha_manager.process import cached_cmd as real
        self.addCleanup(setattr, connector_mod, "cached_cmd", real)
        self.addCleanup(_hermetic_dbus_reader())

    def test_external_connection_before_attempt_is_adopted_without_spawn(self):
        """The manual-adopt case: the device was manually connected, THEN the
        scanner matched it.  The attempt must adopt the link without
        issuing any connect of its own, and the trace must say so."""
        backend = _ExternalStateBackend(connect_script=[SUCCESS_OUTPUT],
                                        external_connected=True)
        tracer = ConnectTracer(_Logger())
        dm = _SlotTrackingDeviceManager()
        conn, mgr, logger, _ = _connector_with(
            backend, tracer=tracer, device_manager=dm, connect_max_retries=1)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        result = conn.handle_device_found(AID_MAC, NAME)
        self.assertTrue(result)
        self.assertEqual(len(backend.connect_calls), 0,
                         "an already-connected device must not be connected again: %r"
                         % (backend.connect_calls,))
        self.assertEqual(tracer.get_state(AID_MAC), CONNECTED)
        self.assertTrue(dm.is_connected(AID_MAC), "session adopts the external link")
        result_notes = [n for s, _, n, _ in tracer._episodes[AID_MAC].events
                        if s == "RESULT"]
        self.assertTrue(
            result_notes and "external" in result_notes[-1],
            "RESULT must state the connection was external: %r" % (result_notes,))
        # The post-connect tail still runs (trust/pair, ASHA start...).
        deadline = time.monotonic() + 3.0
        stages = []
        while time.monotonic() < deadline:
            ep = tracer._episodes.get(AID_MAC)
            stages = [s for s, _, _, _ in ep.events] if ep else []
            if "POST_CONNECT_STARTED" in stages:
                break
            time.sleep(0.02)
        self.assertIn("POST_CONNECT_STARTED", stages,
                      "adoption must dispatch the normal post-connect tail")

    def test_external_connection_during_attempt_resolves_deterministically(self):
        """BlueZ Connected becomes true externally WHILE our connect is
        in flight; bluetoothctl returns.  Exactly one spawn, connected
        state, guard released -- no duplicate connect, no stuck state."""
        backend = _ExternalStateBackend(connect_script=[SUCCESS_OUTPUT],
                                        external_connected=False)
        orig_cmd = backend.cmd

        def connect_flips_external(cmd, **kw):
            out = orig_cmd(cmd, **kw)
            args = [str(c) for c in cmd]
            if len(args) >= 2 and args[1] == "connect":
                # The manual connection completes while our bluetoothctl
                # client is on its way out.
                backend.external_connected = True
            return out

        backend.cmd = connect_flips_external
        tracer = ConnectTracer(_Logger())
        dm = _SlotTrackingDeviceManager()
        conn, mgr, logger, _ = _connector_with(
            backend, tracer=tracer, device_manager=dm, connect_max_retries=2)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        result = conn.handle_device_found(AID_MAC, NAME)

        self.assertTrue(result)
        self.assertEqual(len(backend.connect_calls), 1,
                         "the in-flight attempt must not spawn duplicates")
        self.assertEqual(tracer.get_state(AID_MAC), CONNECTED)
        self.assertTrue(dm.is_connected(AID_MAC))
        # The attempt guard is released: a re-dispatch short-circuits on
        # the session instead of starting a new attempt.
        self.assertTrue(conn.handle_device_found(AID_MAC, NAME))
        self.assertEqual(len(backend.connect_calls), 1)


class Test3_DeviceDisappearsWhileConnecting(unittest.TestCase):
    """Device1 object gone mid-attempt -> terminal, slot released, no
    guaranteed-failure retries."""

    def setUp(self):
        from asha_manager.process import cached_cmd as real
        self.addCleanup(setattr, connector_mod, "cached_cmd", real)
        self.addCleanup(_hermetic_dbus_reader())

    def test_not_available_is_terminal_within_one_attempt(self):
        not_available = (
            "Attempting to connect to %s\n"
            "Device %s not available" % (STALE_MAC_B, STALE_MAC_B))
        backend = _ScriptedBackend(
            connect_script=[None, not_available],  # timeout, then object gone
            info_script=["Device %s not available" % STALE_MAC_B],
        )
        tracer = ConnectTracer(_Logger())
        dm = _SlotTrackingDeviceManager()
        conn, mgr, logger, _ = _connector_with(
            backend, tracer=tracer, device_manager=dm,
            connect_max_retries=4, connect_attempt_timeout=0.6, retry_delay=0.01)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        result = conn.handle_device_found(STALE_MAC_B, "AudioStream Adapter")

        self.assertFalse(result)
        self.assertEqual(
            len(backend.connect_calls), 1,
            "client-side timeout plus Device1 missing must terminate "
            "the attempt without further connects: %r"
            % (backend.connect_calls,))
        self.assertEqual(tracer.get_state(STALE_MAC_B), FAILED)
        self.assertEqual(dm.pending_count(), 0, "slot released despite the mid-attempt disappearance")
        self.assertTrue(any("device object missing" in m for _, m in logger.records),
                        "the terminal reason must be visible in the log")


class Test4_ClientTimeoutKillsSubprocess(unittest.TestCase):
    """The client-side timeout must not leave the underlying bluetoothctl
    client process running indefinitely."""

    def test_cached_cmd_timeout_leaves_no_live_child(self):
        import tempfile
        pid_file = tempfile.NamedTemporaryFile(delete=False, suffix=".pid")
        pid_file.close()
        self.addCleanup(os.unlink, pid_file.name)
        child = (
            "import os, sys, time\n"
            "open(%r, 'w').write(str(os.getpid()))\n"
            "time.sleep(30)\n" % (pid_file.name,)
        )
        cmd = [sys.executable, "-c", child]

        t0 = time.monotonic()
        out = subprocess_cache.cached_cmd(cmd, ttl=0, timeout=0.4)
        dur = time.monotonic() - t0

        self.assertIsNone(out, "a timed-out command is reported as None")
        self.assertLess(dur, 5.0, "the client-side timeout must be honoured promptly")
        time.sleep(0.3)  # allow the reaper to finish
        with open(pid_file.name) as f:
            child_pid = int(f.read().strip())
        with self.assertRaises(ProcessLookupError):
            os.kill(child_pid, 0)


class Test5_RetryDoesNotOverlapUnresolvedAttempt(unittest.TestCase):
    """A second top-level attempt may only start after the first
    concluded; a daemon-side unresolved first attempt surfaces as
    InProgress and is polled, not duplicated."""

    def setUp(self):
        from asha_manager.process import cached_cmd as real
        self.addCleanup(setattr, connector_mod, "cached_cmd", real)
        self.addCleanup(_hermetic_dbus_reader())

    def test_second_attempt_polls_in_progress_instead_of_duplicating(self):
        backend = _ScriptedBackend(
            connect_script=[None, None, IN_PROGRESS_OUTPUT, SUCCESS_OUTPUT],
            info_script=[],
        )

        def info_response():
            # BlueZ flips to Connected only AFTER the third connect (the
            # InProgress poll of attempt 2), deterministically by call
            # count -- attempt 1's polls must always see "no".
            return "Connected: yes" if len(backend.connect_calls) >= 3 else "Connected: no"

        backend.info_script = [info_response]
        conn, mgr, logger, _ = _connector_with(
            backend, connect_max_retries=2, connect_attempt_timeout=0.4,
            retry_delay=0.01)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        first = conn._connect_via_bluetoothctl(MAC)
        self.assertFalse(first, "attempt 1: both iterations time out client-side")
        self.assertEqual(len(backend.connect_calls), 2)

        second = conn._connect_via_bluetoothctl(MAC)
        self.assertTrue(second, "attempt 2 sees BlueZ's InProgress and polls the real outcome")
        self.assertEqual(
            len(backend.connect_calls), 3,
            "the InProgress response must be polled, not answered with "
            "another connect: %r" % (backend.connect_calls,))


class Test6_FailedAttemptsReleaseSlots(unittest.TestCase):
    """Failed/stuck attempts must release their device slots so a newly
    discovered desired device can connect -- no permanent starvation."""

    def setUp(self):
        from asha_manager.process import cached_cmd as real
        self.addCleanup(setattr, connector_mod, "cached_cmd", real)
        self.addCleanup(_hermetic_dbus_reader())

    def _real_device_manager(self, logger):
        from asha_manager.process.device_manager import DeviceManager

        from asha_manager.config.loader import ConfigLoader, ConfigResolver
        from asha_manager.config.defaults import DEFAULTS
        cfg = ConfigResolver(ConfigLoader({}), DEFAULTS)

        lock_manager = SimpleNamespace(
            get_volume=lambda mac: None, set_volume=lambda mac, vol: None)
        runtime = SimpleNamespace(
            upsert_device=lambda *a, **k: None,
            remove_device=lambda *a, **k: None)
        return DeviceManager(cfg, logger, lock_manager, runtime)

    def test_slot_capacity_full_then_recovered(self):
        backend = _ScriptedBackend(
            connect_script=[SUCCESS_OUTPUT],
            info_script=["Connected: yes"],
        )
        # One shared logger for BOTH the connector and the tracer: the
        # "Slot reservation failed" line goes through logger.dev while
        # "device slot capacity full" goes through tracer.rejected.
        logger = _Logger()
        tracer = ConnectTracer(logger)
        conn, mgr, _, _ = _connector_with(
            backend, tracer=tracer, device_manager=None, logger=logger,
            connect_max_retries=1)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)
        dm = self._real_device_manager(logger)
        conn.device_manager = dm

        # Both slots occupied by stuck attempts (the stale-RPA pair).
        self.assertTrue(dm.reserve_slot(STALE_MAC_A, "primary"))
        self.assertTrue(dm.reserve_slot(STALE_MAC_B, "primary"))

        # The desired device is matched while the pool is saturated.
        result = conn.handle_device_found(AID_MAC, NAME)
        self.assertFalse(result)
        self.assertTrue(
            any("Slot reservation failed" in m for _, m in logger.records))
        self.assertTrue(
            any("device slot capacity full" in m for _, m in logger.records))
        self.assertFalse(dm.is_connected(AID_MAC))

        # The stuck attempts eventually fail and release their slots.
        dm.release_slot(STALE_MAC_A)
        dm.release_slot(STALE_MAC_B)

        # Now the desired device connects.
        result = conn.handle_device_found(AID_MAC, NAME)
        self.assertTrue(result)
        self.assertTrue(dm.is_connected(AID_MAC))
        self.assertEqual(dm.total(), 1)
        # The pending reservation was consumed by add(): with 1 slot
        # still free, exactly one more device fits under MAX_DEVICES=2.
        self.assertTrue(dm.reserve_slot("11:22:33:44:55:66", "primary"))
        self.assertFalse(dm.reserve_slot("22:33:44:55:66:77", "primary"))

    def test_failed_connector_attempt_releases_its_slot(self):
        backend = _ScriptedBackend(
            connect_script=[None, None],   # both iterations client-timeout
            info_script=["Connected: no"],
        )
        dm = _SlotTrackingDeviceManager()
        conn, mgr, _, _ = _connector_with(
            backend, device_manager=dm, connect_max_retries=2,
            connect_attempt_timeout=0.4, retry_delay=0.01)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        self.assertFalse(conn.handle_device_found(STALE_MAC_A, "AudioStream Adapter"))
        self.assertEqual(dm.pending_count(), 0,
                         "a timed-out attempt must release its slot")

        # And the released capacity is immediately usable again.
        backend2 = _ScriptedBackend(
            connect_script=[SUCCESS_OUTPUT], info_script=["Connected: yes"])
        conn.backend = backend2
        connector_mod.cached_cmd = backend2.cmd
        self.assertTrue(conn.handle_device_found(AID_MAC, NAME))
        self.assertTrue(dm.is_connected(AID_MAC))


if __name__ == "__main__":
    unittest.main(verbosity=2)
