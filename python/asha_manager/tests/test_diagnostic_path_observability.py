#!/usr/bin/env python3
"""MAINT-021 regression tests: the five validated high-value diagnostic
paths must be observable at the default log level.

The 2026-10-15 maintainability audit (MAINT-021, confirmed by the
second-pass validation) identified five diagnostic paths whose failures
were invisible at the default INFO level because they logged at DEBUG
or were swallowed entirely:

1. BluezDBusInterface.resolve_device_path: GetManagedObjects failure
   (the D-Bus-outage-vs-device-absent discriminator) logged at DEBUG --
   now a WARNING, rate-limited per address so polling callers during an
   outage cannot spam the log.

2. AshaMonitor._log_raw: the "[SINK-OUTPUT]" forensic mirror died in
   ``except Exception: pass`` -- now one WARNING per session (the
   failure can recur per stream line, so the output is bounded by a
   once-per-session gate) while the reader thread keeps running.

3. BluetoothConnector._remove_failed_connection: policy-removal failure
   logged at DEBUG -- now a WARNING with the traceback.

4. BluetoothConnector._kill_proc: a failed kill() was swallowed
   silently and a failed terminate()/poll() logged at DEBUG -- both are
   now WARNINGs (disjoint failure modes: the inner one covers kill()
   raising, the outer one covers terminate()/poll() raising; the
   EXPECTED wait-timeout path stays silent).

5. DbusProxy.stop: a failed GLib mainloop quit was swallowed silently
   -- now a WARNING; the bounded join and thread-liveness warning
   remain the backstop.

Each test drives the exact production code path (no source inspection)
and pins the log LEVEL, not just the message, so a future regression
back to DEBUG/silent fails here.
"""
import importlib
import os
import subprocess
import sys
import threading
import traceback
import time
import unittest
from types import SimpleNamespace
from unittest.mock import Mock

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from _bluez_stub import _install_dbus_stub, _Logger as _StubLogger  # noqa: E402


class _RecordingLogger:
    """Minimal capture logger recording (level, formatted message)."""

    def __init__(self, debug_raises=None, info_raises=None):
        self.records = []
        self._debug_raises = debug_raises
        self._info_raises = info_raises

    def _rec(self, level, msg, *a):
        try:
            self.records.append((level, msg % a if a else msg))
        except Exception:
            self.records.append((level, str(msg)))

    def debug(self, msg, *a, **k):
        if self._debug_raises is not None:
            raise self._debug_raises
        self._rec("debug", msg, *a)

    def info(self, msg, *a, **k):
        if self._info_raises is not None:
            raise self._info_raises
        self._rec("info", msg, *a)

    def warning(self, msg, *a, **k):
        self._rec("warning", msg, *a)
        if k.get("exc_info"):
            exc = k["exc_info"]
            # Emulate stdlib logging: exc_info is part of the SAME record.
            suffix = repr(exc) if isinstance(exc, BaseException) else (
                traceback.format_exc() if exc is True else str(exc))
            level, text = self.records[-1]
            self.records[-1] = (level, f"{text}\n{suffix}")

    def error(self, msg, *a, **k):
        self._rec("error", msg, *a)

    def warnings(self):
        return [m for lvl, m in self.records if lvl == "warning"]


# ---------------------------------------------------------------------------
# 1. GetManagedObjects resolution failure -> rate-limited WARNING
# ---------------------------------------------------------------------------

class TestResolvedPathFailureWarning(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls._stub_names = _install_dbus_stub()
        import asha_manager.bluetooth.backend.dbus as mod
        cls._mod = importlib.reload(mod)
        cls._iface_cls = mod.BluezDBusInterface

    @classmethod
    def tearDownClass(cls):
        for name in cls._stub_names:
            sys.modules.pop(name, None)
        importlib.reload(cls._mod)  # restore production HAS_DBUS state

    def _make_iface(self, logger):
        iface = self._iface_cls.__new__(self._iface_cls)
        iface.config = None
        iface.logger = logger
        iface.bus = Mock()
        iface._scanning = False
        iface._device_paths = {}
        iface._device_paths_lock = threading.Lock()
        iface._path_miss_log = {}
        # NOTE: _resolve_fail_log is deliberately NOT wired here -- the
        # rate-limit state must lazily initialize so hand-wired (minimal
        # / test) instances keep working.
        om = Mock()
        om.GetManagedObjects = Mock(side_effect=RuntimeError("bus is gone"))
        iface.device_manager = om
        return iface

    def test_get_managed_objects_failure_warns_not_debug(self):
        logger = _RecordingLogger()
        iface = self._make_iface(logger)
        self.assertIsNone(iface.resolve_device_path("AA:BB:CC:DD:EE:01"))
        self.assertEqual(len(logger.warnings()), 1,
                         "the resolution failure must be visible at WARNING")
        self.assertIn("AA:BB:CC:DD:EE:01", logger.warnings()[0])
        self.assertIn("bus is gone", logger.warnings()[0])
        self.assertNotIn(("debug",), [(l,) for l, _ in logger.records])

    def test_repeated_failure_is_rate_limited_per_address(self):
        logger = _RecordingLogger()
        iface = self._make_iface(logger)
        for _ in range(5):
            self.assertIsNone(iface.resolve_device_path("AA:BB:CC:DD:EE:01"))
        self.assertEqual(len(logger.warnings()), 1,
                         "polling callers during an outage must not spam "
                         "one warning per call")
        self.assertEqual(om_calls(iface), 5,
                         "the rate limit bounds LOGGING only; the retry "
                         "semantics (a real GetManagedObjects attempt per "
                         "call) are unchanged")

    def test_rate_limit_is_per_address(self):
        logger = _RecordingLogger()
        iface = self._make_iface(logger)
        iface.resolve_device_path("AA:BB:CC:DD:EE:01")
        iface.resolve_device_path("AA:BB:CC:DD:EE:02")
        self.assertEqual(len(logger.warnings()), 2,
                         "a different address gets its own budget")

    def test_cached_hit_never_calls_get_managed_objects(self):
        logger = _RecordingLogger()
        iface = self._make_iface(logger)
        with iface._device_paths_lock:
            iface._device_paths["aa:bb:cc:dd:ee:01"] = "/dev_01"
        self.assertEqual(iface.resolve_device_path("AA:BB:CC:DD:EE:01"),
                         "/dev_01")
        iface.device_manager.GetManagedObjects.assert_not_called()
        self.assertEqual(logger.warnings(), [])


def om_calls(iface):
    return iface.device_manager.GetManagedObjects.call_count


# ---------------------------------------------------------------------------
# 2. ASHA raw-stream mirror failure -> once-per-session WARNING
# ---------------------------------------------------------------------------

class TestRawMirrorFailureGate(unittest.TestCase):
    def _make_monitor(self, logger):
        from asha_manager.bluetooth.asha_monitor import AshaMonitor
        from asha_manager.process import AshaStreamParser
        import unittest.mock as mock

        settings = SimpleNamespace(
            critical_restart=True, restart_on_critical=True,
            timeout_teardown=True, timeout_qs=30.0,
            suppress_restart_during_partial=True, reader_join_timeout=2.0,
            select_timeout=0.05, read_buf_size=4096,
            lifecycle_join_timeout=2.0,
        )
        context = SimpleNamespace(
            runtime=SimpleNamespace(asha_handle=None, asha_started=False,
                                     asha_lock=threading.RLock()),
            event_bus=SimpleNamespace(publish=lambda e: None),
            mode_override=None,
        )
        with mock.patch.object(AshaStreamParser, "from_settings",
                               return_value=SimpleNamespace(feed=lambda d: [])):
            return AshaMonitor(settings, context, SimpleNamespace(), None,
                               None, None, logger, False)

    def test_mirror_failure_warns_once_and_reader_thread_survives(self):
        logger = _RecordingLogger(info_raises=RuntimeError("stderr blocked"))
        monitor = self._make_monitor(logger)
        # The mirror logger is broken (its INFO sink raises): the
        # failure used to be swallowed silently for the whole session.
        for _ in range(3):
            monitor._log_raw(b"line one\n")  # must not raise
            monitor._flush_raw()             # must not raise
        self.assertEqual(len(logger.warnings()), 1,
                         "exactly ONE warning per session: the failure can "
                         "recur per stream line, so the diagnostic output "
                         "is bounded by a once-per-session gate")
        self.assertIn("raw-stream mirror", logger.warnings()[0])
        self.assertIn("stderr blocked", logger.warnings()[0])

    def test_mirror_gate_does_not_break_normal_logging(self):
        logger = _RecordingLogger()
        monitor = self._make_monitor(logger)
        monitor._log_raw(b"good line\n")
        self.assertIn("[SINK-OUTPUT] good line",
                      [m for l, m in logger.records if l == "info"])
        self.assertEqual(logger.warnings(), [])

    def test_warning_call_itself_is_guarded(self):
        # A failing logger is one plausible CAUSE of the mirror failure,
        # so the WARNING emission must not be able to take down the
        # reader thread either.
        class _AllRaise(_RecordingLogger):
            def warning(self, msg, *a, **k):
                raise RuntimeError("logging is fully broken")

        logger = _AllRaise()
        monitor = self._make_monitor(logger)
        monitor._log_raw(b"line\n")  # must not raise
        monitor._flush_raw()         # must not raise


# ---------------------------------------------------------------------------
# 3. Policy-removal failure -> WARNING with traceback
# ---------------------------------------------------------------------------

class TestPolicyRemovalFailureWarning(unittest.TestCase):
    def _make_connector(self):
        from test_connect_dedup_and_trace import _settings
        from test_connection_outcome_profile import make_connector

        owner = make_connector(_settings())
        owner._is_obsolete = Mock(return_value=False)
        owner.logger = _RecordingLogger()
        return owner

    def test_policy_removal_failure_warns(self):
        owner = self._make_connector()
        policy = Mock()
        policy.remove_for_connection_failure = Mock(
            side_effect=RuntimeError("policy blew up"))
        owner._removal_policy = policy

        owner._remove_failed_connection("AA:BB:CC:DD:EE:01")  # must not raise

        self.assertEqual(len(owner.logger.warnings()), 1,
                         "a failed policy removal leaves stale cleanup "
                         "state; it must be visible at WARNING")
        self.assertIn("AA:BB:CC:DD:EE:01", owner.logger.warnings()[0])
        self.assertIn("policy blew up", owner.logger.warnings()[0])

    def test_successful_policy_removal_is_silent(self):
        owner = self._make_connector()
        policy = Mock()
        owner._removal_policy = policy
        owner._remove_failed_connection("AA:BB:CC:DD:EE:01")
        policy.remove_for_connection_failure.assert_called_once_with(
            "AA:BB:CC:DD:EE:01", permanent=False, retry_exhausted=True)
        self.assertEqual(owner.logger.warnings(), [])


# ---------------------------------------------------------------------------
# 4. kill_proc failures -> WARNING; expected wait-timeout stays silent
# ---------------------------------------------------------------------------

class TestKillProcFailureWarning(unittest.TestCase):
    def _make_connector(self):
        from test_connect_dedup_and_trace import _settings
        from test_connection_outcome_profile import make_connector

        owner = make_connector(_settings(connect_proc_kill_wait=0.5))
        owner.logger = _RecordingLogger()
        return owner

    def test_failed_kill_is_visible(self):
        owner = self._make_connector()
        proc = Mock()
        proc.poll.return_value = None
        proc.wait.side_effect = subprocess.TimeoutExpired("fake", 0.5)
        proc.kill.side_effect = RuntimeError("no such process")

        owner._kill_proc(proc)  # must not raise

        self.assertEqual(len(owner.logger.warnings()), 1,
                         "a failed kill leaves the connect process "
                         "running; that must be visible at WARNING")
        self.assertIn("kill", owner.logger.warnings()[0])
        self.assertIn("no such process", owner.logger.warnings()[0])
        # The signal sequence is unchanged by the new logging: poll ->
        # terminate -> wait(timeout) -> kill.
        self.assertEqual(
            [c[0] for c in proc.mock_calls],
            ['poll', 'terminate', 'wait', 'kill'])

    def test_failed_terminate_is_visible(self):
        owner = self._make_connector()
        proc = Mock()
        proc.poll.return_value = None
        proc.terminate.side_effect = RuntimeError("process already reaped")

        owner._kill_proc(proc)  # must not raise

        self.assertEqual(len(owner.logger.warnings()), 1,
                         "a failed terminate means the cleanup did not "
                         "happen; it must be visible at WARNING")
        self.assertIn("process already reaped", owner.logger.warnings()[0])

    def test_expected_wait_timeout_stays_silent(self):
        owner = self._make_connector()
        proc = Mock()
        proc.poll.return_value = None
        proc.wait.side_effect = subprocess.TimeoutExpired("fake", 0.5)
        proc.kill.return_value = None

        owner._kill_proc(proc)  # must not raise

        self.assertEqual(owner.logger.warnings(), [],
                         "the process outliving the grace wait is the "
                         "EXPECTED trigger for kill(); it must not log")
        self.assertIsNotNone(proc.kill.call_args_list,
                             "the escalation to kill() still happens")


# ---------------------------------------------------------------------------
# 5. DbusProxy.stop: GLib mainloop quit failure -> WARNING
# ---------------------------------------------------------------------------

class TestGlibLoopQuitFailureWarning(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        from _bluez_stub import _install_gi_stub
        cls._dbus_names = _install_dbus_stub()
        cls._gi_names = _install_gi_stub()
        import asha_manager.bluetooth.backend.dbus as mod
        cls._mod = importlib.reload(mod)
        cls._proxy_cls = mod.DbusProxy

    @classmethod
    def tearDownClass(cls):
        from _bluez_stub import _remove_gi_stub
        for name in cls._dbus_names:
            sys.modules.pop(name, None)
        if cls._gi_names is not None:
            _remove_gi_stub(cls._gi_names)
        importlib.reload(cls._mod)

    def _make_proxy(self, logger):
        from test_dbus_proxy_architecture import _FakeConfig
        proxy = self._proxy_cls(_FakeConfig(), logger)
        deadline = time.monotonic() + 5.0
        while not proxy._init_failed.is_set() and not proxy._healthy.is_set():
            if time.monotonic() > deadline:
                self.fail("proxy worker did not reach an init state")
            time.sleep(0.01)
        proxy._real = Mock()
        proxy._init_failed.clear()
        return proxy

    def test_failed_glib_quit_warns_and_stop_completes(self):
        logger = _StubLogger()
        proxy = self._make_proxy(logger)
        loop = Mock()
        loop.quit.side_effect = RuntimeError("loop already disposed")
        dead_thread = Mock()
        dead_thread.is_alive.return_value = False
        proxy._glib_loop = loop
        proxy._glib_loop_thread = dead_thread

        proxy.stop()  # must not raise

        warnings = [m for lvl, m in logger.records if lvl == "warning"]
        self.assertTrue(any("quit" in w.lower() for w in warnings),
                         f"the failed GLib quit must be visible at WARNING, "
                         f"got: {warnings}")
        self.assertEqual(len([w for w in warnings if "quit" in w.lower()]), 1)
        proxy._real.close.assert_called_once_with()

        # Idempotence and rejection semantics are unchanged.
        proxy.stop()
        new_calls = [m for lvl, m in logger.records if lvl == "warning"]
        self.assertEqual(len([w for w in new_calls if "quit" in w.lower()]), 1,
                         "stop() stays idempotent; no duplicate warning")

    def test_successful_quit_stays_silent(self):
        logger = _StubLogger()
        proxy = self._make_proxy(logger)
        loop = Mock()
        dead_thread = Mock()
        dead_thread.is_alive.return_value = False
        proxy._glib_loop = loop
        proxy._glib_loop_thread = dead_thread

        proxy.stop()

        warnings = [m for lvl, m in logger.records if lvl == "warning"]
        self.assertEqual([w for w in warnings if "quit" in w.lower()], [],
                         "a successful quit must not log")
        loop.quit.assert_called_once_with()
