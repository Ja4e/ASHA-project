#!/usr/bin/env python3
"""Regression tests for the per-mac connect-failure cooldown.

Task 14 root-caused the 2026-09-21 slot-starvation incident: stale-RPA
objects of the rotating-address aids are re-enumerated on every discovery
pass, match by name, and were re-dispatched INSTANTLY after each failed
connect (the scanner releases its processed entry on failure so "a fresh
discovery is a legitimate retry").  Two stale RPAs therefore monopolised
both device slots with hung connects cycle after cycle and the aid's
CURRENT RPA could not win a slot ("device slot capacity full").

Task 14 made each such failure fast (terminal on the first "not
available"); this cooldown closes the remaining loop: after a definitive
failed connect attempt a mac stops winning dispatches for
APP.CONNECT_FAILURE_COOLDOWN seconds (DEFAULTS: 30.0; 0 disables).

Pinned here:

  C1  a FIRST definitive failure starts the cooldown (the 2026-09-22
      60:C0 incident redispatched one second after the first 30 s
      timeout because the previous threshold of 2 left it "retry
      eligible").
  C2  while cooling, the next dispatch for that mac is rejected BEFORE
      any slot reservation or connect spawn, with an explicit REJECTED
      reason.
  C3  cooldown expiry restores normal dispatch.
  C4  success clears the mac's failure history (a later episode needs
      a fresh failure again).
  C5  an ALREADY-CONNECTED device is still ADOPTED during its cooldown
      window (manual connection while cooling) -- the adopt probe sits
      BEFORE the connector's cooldown gate by design -- and adoption
      clears the history.
  C6  capacity/semaphore/filter rejections never count as device
      failures (no attempt was made), so they cannot start a cooldown.
  S1  the scanner dispatch gate (set_cooldown_check) rejects cooling
      macs BEFORE tracer.match()/processed-set/submit -- no connect-pool
      worker, no state reset, no processed entry.
  S2  a clear cooldown check leaves dispatch exactly as before (the
      FAILED-retry contract of test_scanner_dispatch_state holds with
      the gate wired).
  S3  an unwired gate (None, incl. __new__-built harnesses) preserves
      the historical behavior.
"""
import os
import sys
import time
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from asha_manager.bluetooth import connector as connector_mod
from asha_manager.bluetooth.connect_trace import (
    CONNECTED, FAILED, QUEUED, ConnectTracer,
)
from test_connect_dedup_and_trace import (  # noqa: E402  (shared fakes)
    MAC, NAME, SUCCESS_OUTPUT, _Logger, _ScriptedBackend, _make_connector,
)
from test_connect_success_validation import (  # noqa: E402  (shared fakes)
    _ExternalStateBackend, _SlotTrackingDeviceManager, _hermetic_dbus_reader,
)
from test_scanner_dispatch_state import (  # noqa: E402  (shared fakes)
    _Logger as _ScanLogger, _make_scanner,
)

COOLDOWN = 5.0


def _log_text(logger, needle):
    """Messages from the connector-side _Logger (plain (level, msg) records)."""
    return [msg for _, msg in logger.records if needle in msg]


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


class _CooldownTestBase(unittest.TestCase):
    def setUp(self):
        from asha_manager.process import cached_cmd as real
        self.addCleanup(setattr, connector_mod, "cached_cmd", real)
        self.addCleanup(_hermetic_dbus_reader())


class TestConnectorCooldownGate(_CooldownTestBase):
    """Connector-level bookkeeping and pre-spawn gate."""

    def test_1a_first_failure_starts_cooldown(self):
        backend = _ScriptedBackend(connect_script=[""], info_script=["Connected: no"])
        tracer = ConnectTracer(_Logger())
        dm = _SlotTrackingDeviceManager()
        conn, mgr, logger, _ = _connector_with(
            backend, tracer=tracer, device_manager=dm,
            connect_failure_cooldown=COOLDOWN)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        result = conn.handle_device_found(MAC, NAME)

        self.assertFalse(result)
        self.assertEqual(tracer.get_state(MAC), FAILED)
        self.assertEqual(conn._connect_failure_count(MAC), 1)
        remaining = conn.connect_failure_cooldown_remaining(MAC)
        self.assertGreater(remaining, 0.0)
        self.assertLessEqual(remaining, COOLDOWN)

    def test_1b_cooling_mac_is_not_redispatched(self):
        backend = _ScriptedBackend(connect_script=[""], info_script=["Connected: no"])
        tracer = ConnectTracer(_Logger())
        conn, mgr, logger, _ = _connector_with(
            backend, tracer=tracer, connect_failure_cooldown=COOLDOWN)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        self.assertFalse(conn.handle_device_found(MAC, NAME))
        self.assertGreater(conn.connect_failure_cooldown_remaining(MAC), 0.0)
        self.assertEqual(conn._connect_failure_count(MAC), 1)

    def test_1c_cooldown_gate_blocks_spawn_and_slot(self):
        backend = _ScriptedBackend(connect_script=[""], info_script=["Connected: no"])
        # ONE shared logger for tracer + connector so assertions see both.
        logger = _Logger()
        tracer = ConnectTracer(logger)
        dm = _SlotTrackingDeviceManager()
        conn, mgr, _, _ = _connector_with(
            backend, tracer=tracer, device_manager=dm, logger=logger,
            connect_failure_cooldown=COOLDOWN, connect_max_retries=2)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        # One definitive failed attempt starts the cooldown.
        self.assertFalse(conn.handle_device_found(MAC, NAME))
        spawns_after_failures = len(backend.connect_calls)
        infos_after_failures = len(backend.info_calls)
        self.assertGreater(spawns_after_failures, 0)

        # The cooling mac bounces off the gate: no spawn, no probe, no slot.
        result = conn.handle_device_found(MAC, NAME)

        self.assertFalse(result)
        self.assertEqual(
            len(backend.connect_calls), spawns_after_failures,
            "a cooling mac must never spawn another connect")
        self.assertEqual(
            len(backend.info_calls), infos_after_failures,
            "the connector gate sits after the adopt probe; nothing else may run")
        self.assertEqual(dm.pending_count(), 0, "no slot may be reserved")
        self.assertTrue(any(
            "connect failure cooldown active" in m and "REJECTED" in m
            for m in _log_text(logger, "REJECTED")), logger.records)
        # The attempt guard is released by the normal exit path.
        self.assertTrue(conn._try_acquire_attempt(MAC))
        conn._release_attempt(MAC)

    def test_1d_cooldown_expiry_restores_dispatch(self):
        # NOTE: the verify (info) call only runs after a SUCCESS marker, so
        # the info_script is consumed only by the succeeding attempt.
        backend = _ScriptedBackend(
            connect_script=["", SUCCESS_OUTPUT],
            info_script=["Connected: yes"])
        tracer = ConnectTracer(_Logger())
        conn, mgr, logger, _ = _connector_with(
            backend, tracer=tracer, connect_failure_cooldown=0.15,
            connect_max_retries=1)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        self.assertFalse(conn.handle_device_found(MAC, NAME))
        self.assertGreater(conn.connect_failure_cooldown_remaining(MAC), 0.0)

        time.sleep(0.2)
        self.assertEqual(conn.connect_failure_cooldown_remaining(MAC), 0.0)

        spawns = len(backend.connect_calls)
        self.assertTrue(conn.handle_device_found(MAC, NAME),
                        "dispatch must flow normally after the cooldown expires")
        self.assertGreater(len(backend.connect_calls), spawns)

    def test_1e_success_clears_failure_history(self):
        backend = _ScriptedBackend(
            connect_script=["", SUCCESS_OUTPUT, ""],
            info_script=["Connected: yes", "Connected: no"])
        tracer = ConnectTracer(_Logger())
        conn, mgr, logger, _ = _connector_with(
            backend, tracer=tracer, connect_failure_cooldown=0.15,
            connect_max_retries=1)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        self.assertFalse(conn.handle_device_found(MAC, NAME))   # failure #1
        time.sleep(0.2)  # let the cooldown expire so success can dispatch
        self.assertTrue(conn.handle_device_found(MAC, NAME))    # success
        self.assertEqual(tracer.get_state(MAC), CONNECTED)
        self.assertEqual(conn._connect_failure_count(MAC), 0,
                         "success must clear the failure history")
        self.assertEqual(conn.connect_failure_cooldown_remaining(MAC), 0.0,
                         "success must clear any active cooldown")

        # History is clean: a later episode needs a fresh failure to
        # start the cooldown again (had the success not cleared, the
        # leftover count would keep the mac cooling).
        conn._record_connect_failure(MAC)
        self.assertEqual(conn._connect_failure_count(MAC), 1)
        self.assertGreater(conn.connect_failure_cooldown_remaining(MAC), 0.0)

    def test_1f_already_connected_device_is_adopted_during_cooldown(self):
        backend = _ExternalStateBackend(connect_script=[SUCCESS_OUTPUT])
        tracer = ConnectTracer(_Logger())
        dm = _SlotTrackingDeviceManager()
        conn, mgr, logger, _ = _connector_with(
            backend, tracer=tracer, device_manager=dm,
            connect_failure_cooldown=COOLDOWN, connect_max_retries=2)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        # Two consecutive failures put the mac on cooldown.
        self.assertFalse(conn.handle_device_found(MAC, NAME))
        self.assertFalse(conn.handle_device_found(MAC, NAME))
        self.assertGreater(conn.connect_failure_cooldown_remaining(MAC), 0.0)
        spawns = len(backend.connect_calls)

        # The manual connection happens while the mac is cooling.
        backend.external_connected = True

        result = conn.handle_device_found(MAC, NAME)

        self.assertTrue(result, "an already-connected device must be adopted "
                                "even while its cooldown is active")
        self.assertEqual(
            len(backend.connect_calls), spawns,
            "adoption must not spawn a connect")
        self.assertEqual(tracer.get_state(MAC), CONNECTED)
        self.assertEqual(
            conn.connect_failure_cooldown_remaining(MAC), 0.0,
            "adoption must clear the failure history")

    def test_1g_capacity_rejection_is_not_a_device_failure(self):
        backend = _ScriptedBackend(connect_script=[""], info_script=["Connected: no"])
        tracer = ConnectTracer(_Logger())
        dm = _SlotTrackingDeviceManager(max_devices=0)  # always "capacity full"
        conn, mgr, logger, _ = _connector_with(
            backend, tracer=tracer, device_manager=dm,
            connect_failure_cooldown=COOLDOWN)
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        for _ in range(3):
            self.assertFalse(conn.handle_device_found(MAC, NAME))

        self.assertEqual(conn._connect_failure_count(MAC), 0,
                         "no attempt was made; capacity rejections must not "
                         "count as device failures")
        self.assertEqual(conn.connect_failure_cooldown_remaining(MAC), 0.0)
        self.assertEqual(len(backend.connect_calls), 0)

    def test_1h_disabled_cooldown_keeps_historical_behavior(self):
        """connect_failure_cooldown=0.0 (the dataclass default) must keep
        every existing flow unchanged -- unlimited immediate re-dispatches."""
        backend = _ScriptedBackend(connect_script=[""], info_script=["Connected: no"])
        tracer = ConnectTracer(_Logger())
        conn, mgr, logger, _ = _connector_with(
            backend, tracer=tracer, connect_max_retries=1)  # no cooldown kwarg
        self.addCleanup(mgr.stop)
        self.addCleanup(conn.close)

        for _ in range(3):
            self.assertFalse(conn.handle_device_found(MAC, NAME))

        self.assertEqual(conn._connect_failure_count(MAC), 0)
        spawns = len(backend.connect_calls)
        self.assertFalse(conn.handle_device_found(MAC, NAME))
        self.assertGreater(len(backend.connect_calls), spawns,
                           "with the mechanism disabled, dispatch must never block")


class TestScannerCooldownDispatchGate(unittest.TestCase):
    """Scanner-level dispatch gate (set_cooldown_check)."""

    def test_s1_cooling_mac_is_never_submitted_and_state_not_reset(self):
        logger = _ScanLogger()
        tracer = ConnectTracer(logger)
        tracer.set_state(MAC, FAILED)
        s = _make_scanner(tracer, is_connected=lambda m: False, logger=logger)
        s.set_cooldown_check(lambda mac: 7.5)

        s._maybe_dispatch(MAC, NAME)

        self.assertEqual(s._connect_pool.submitted, [])
        self.assertEqual(tracer.get_state(MAC), FAILED,
                         "the gate must fire BEFORE tracer.match() resets to QUEUED")
        self.assertNotIn(MAC, s._processed,
                         "no processed entry may be added for a cooling mac")
        self.assertTrue(any(
            "connect failure cooldown active" in m for m in logger.find("REJECTED")))

    def test_s2_clear_gate_preserves_failed_retry_contract(self):
        logger = _ScanLogger()
        tracer = ConnectTracer(logger)
        tracer.set_state(MAC, FAILED)
        s = _make_scanner(tracer, is_connected=lambda m: False, logger=logger)
        s.set_cooldown_check(lambda mac: 0.0)

        s._maybe_dispatch(MAC, NAME)

        self.assertEqual(len(s._connect_pool.submitted), 1)
        self.assertTrue(logger.find("retry eligible"))
        self.assertEqual(tracer.get_state(MAC), QUEUED)

    def test_s3_unwired_gate_preserves_historical_behavior(self):
        """No set_cooldown_check call (and __new__-built harnesses) must
        behave exactly as before the feature existed."""
        logger = _ScanLogger()
        tracer = ConnectTracer(logger)
        tracer.set_state(MAC, FAILED)
        s = _make_scanner(tracer, is_connected=lambda m: False, logger=logger)
        self.assertIsNone(s._cooldown_check)

        s._maybe_dispatch(MAC, NAME)

        self.assertEqual(len(s._connect_pool.submitted), 1)
        self.assertTrue(logger.find("retry eligible"))


if __name__ == "__main__":
    unittest.main()
