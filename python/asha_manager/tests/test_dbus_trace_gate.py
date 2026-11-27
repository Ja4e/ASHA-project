
#!/usr/bin/env python3
"""Regression tests for the ASHA_DBUS_TRACE gate and the worker-side
`result-dropped` trace stage.

Contract:

* ASHA_DBUS_TRACE unset  -> the pre-existing behavior: [DBUS-TRACE]
  lines are logged at DEBUG level (visible only with app debug
  logging enabled);
* ASHA_DBUS_TRACE=1      -> the detailed D-Bus trace is explicitly
  enabled: trace lines at INFO level (visible without turning on all
  application debug logging);
* ASHA_DBUS_TRACE=0      -> trace lines suppressed entirely.
* The gate only selects the log level of the trace lines; it must not
  change D-Bus execution behavior (same results, same bus traffic).
* All stages remain request-id (rid) correlated.

`result-dropped` (worker-side) is distinct from `CALLER_TIMEOUT`
(caller-side): the caller stopped waiting; the worker later produced a
result that no longer had a waiting caller and discarded it.  Both
lines carry the same rid, and result-dropped must NOT appear on a
healthy (non-timed-out) call.
"""
import importlib
import os
import re
import sys
import threading
import time
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from _bluez_stub import (  # noqa: E402
    _DeviceObject,
    _FakeBus,
    _FakeObjectManager,
    _Logger,
    _install_dbus_stub,
)
from test_dbus_pair_skip import (  # noqa: E402
    DEVICE1,
    DEVICE_PATH,
    MAC,
    PROPS,
    _tree,
)


class _FakeConfig:
    def get(self, key, type_hint, default, cli_key=None, env_key=None):
        if env_key is not None:
            import os
            if env_key in os.environ:
                return os.environ[env_key]
        return default


class _TraceTestBase(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls._stub_names = _install_dbus_stub()
        import asha_manager.bluetooth.backend.dbus as mod
        cls._mod = importlib.reload(mod)
        cls._proxy_cls = mod.DbusProxy
        cls._iface_cls = mod.BluezDBusInterface

    @classmethod
    def tearDownClass(cls):
        for name in cls._stub_names:
            sys.modules.pop(name, None)
        importlib.reload(cls._mod)

    def setUp(self):
        self._saved_env = os.environ.pop("ASHA_DBUS_TRACE", None)
        self._mod._TRACE_ENV_MODE = None  # force a fresh env read
        self.addCleanup(self._restore_env)

    def _restore_env(self):
        self._mod._TRACE_ENV_MODE = None
        if self._saved_env is None:
            os.environ.pop("ASHA_DBUS_TRACE", None)
        else:
            os.environ["ASHA_DBUS_TRACE"] = self._saved_env

    # -- fakes -----------------------------------------------------------

    def _make_device_obj(self):
        calls = []

        def _get(iface_name, prop):
            if iface_name != DEVICE1:
                raise AssertionError("unexpected interface %r" % iface_name)
            if prop in ("Paired", "Bonded"):
                return False
            return True

        return _DeviceObject({(PROPS, "Get"): _get}, calls), calls

    def _make_iface(self, device_obj, om=None):
        bus = _FakeBus({DEVICE_PATH: device_obj})
        iface = self._iface_cls.__new__(self._iface_cls)
        iface.config = _FakeConfig()
        iface.logger = _Logger()
        iface.bus = bus
        iface.device_manager = om or _FakeObjectManager(_tree())
        iface._scanning = False
        iface._device_paths = {}
        iface._device_paths_lock = threading.Lock()
        iface._path_miss_log = {}
        iface._char_paths = {}
        iface._char_paths_lock = threading.Lock()
        iface._ad_manager_iface = "org.bluez.LEAdvertisingManager1"
        iface.adapter = object()
        return iface

    def _make_proxy(self, iface):
        proxy = self._proxy_cls(_FakeConfig(), _Logger())
        deadline = time.monotonic() + 5.0
        while not proxy._init_failed.is_set() and not proxy._healthy.is_set():
            if time.monotonic() > deadline:
                self.fail("proxy worker did not reach an init state")
            time.sleep(0.01)
        self.assertTrue(proxy._init_failed.is_set())
        proxy._real = iface
        proxy._init_failed.clear()
        return proxy

    @staticmethod
    def _trace_records(logger):
        return [(lvl, m) for lvl, m in logger.records
                if "[DBUS-TRACE]" in m]

    @staticmethod
    def _ts(line):
        m = re.search(r"t=([\d.]+)", line)
        return float(m.group(1)) if m else None


class TestTraceGate(_TraceTestBase):
    def _run_one_call(self):
        obj, calls = self._make_device_obj()
        iface = self._make_iface(obj)
        proxy = self._make_proxy(iface)
        try:
            val = proxy.is_connected(MAC)
        finally:
            proxy.stop()
        return val, proxy, len(calls)

    def test_default_mode_keeps_trace_at_debug_level(self):
        val, proxy, n_calls = self._run_one_call()
        self.assertTrue(val)
        self.assertEqual(n_calls, 1)
        recs = self._trace_records(proxy.logger)
        self.assertTrue(recs, "trace lines must still be emitted by default")
        self.assertEqual({lvl for lvl, _m in recs}, {"debug"},
                         "default mode must preserve the pre-existing "
                         "behavior: trace at DEBUG level")
        self.assertIn("stage=CALLER_RECEIVED", proxy.logger.all_text())
        self.assertNotIn("stage=result-dropped", proxy.logger.all_text(),
                         "a healthy call must never produce result-dropped")

    def test_env_1_enables_info_level_trace(self):
        os.environ["ASHA_DBUS_TRACE"] = "1"
        self._mod._TRACE_ENV_MODE = None
        val, proxy, _ = self._run_one_call()
        self.assertTrue(val)
        recs = self._trace_records(proxy.logger)
        self.assertTrue(recs)
        self.assertEqual({lvl for lvl, _m in recs}, {"info"},
                         "ASHA_DBUS_TRACE=1 must emit the detailed trace "
                         "at INFO level (visible without app debug)")
        for stage in ("CALL_ENTER", "REQUEST_QUEUED", "WORKER_DEQUEUED",
                      "METHOD_ENTERED", "RESULT_QUEUED", "CALLER_RECEIVED"):
            self.assertIn("stage=%s" % stage, proxy.logger.all_text())

    def test_env_0_suppresses_trace(self):
        os.environ["ASHA_DBUS_TRACE"] = "0"
        self._mod._TRACE_ENV_MODE = None
        val, proxy, n_calls = self._run_one_call()
        self.assertTrue(val, "the gate must not change execution")
        self.assertEqual(n_calls, 1, "the D-Bus call must still happen "
                                     "exactly once")
        self.assertEqual(self._trace_records(proxy.logger), [],
                         "ASHA_DBUS_TRACE=0 must suppress all trace lines")

    def test_gate_does_not_change_execution_behavior(self):
        results = []
        for mode in (None, "1", "0"):
            if mode is None:
                self._mod._TRACE_ENV_MODE = None
            else:
                os.environ["ASHA_DBUS_TRACE"] = mode
                self._mod._TRACE_ENV_MODE = None
            obj, calls = self._make_device_obj()
            iface = self._make_iface(obj)
            proxy = self._make_proxy(iface)
            try:
                results.append(proxy.is_connected(MAC))
            finally:
                proxy.stop()
            self.assertEqual(len(calls), 1,
                             "trace gating must not add or remove D-Bus "
                             "traffic (mode=%r)" % mode)
        self.assertEqual(results, [True, True, True])


class TestResultDroppedStage(_TraceTestBase):
    def test_caller_timeout_is_distinct_from_worker_result_dropped(self):
        obj, calls = self._make_device_obj()

        def _slow_get(iface_name, prop):
            time.sleep(0.3)
            return True

        obj._handlers[(PROPS, "Get")] = _slow_get
        iface = self._make_iface(obj)
        proxy = self._make_proxy(iface)
        try:
            # caller budget << worker duration
            with self.assertRaises(TimeoutError):
                proxy._call("is_connected", MAC, timeout=0.05)

            # wait for the worker to finish and drop the result
            deadline = time.monotonic() + 5.0
            while "stage=result-dropped" not in proxy.logger.all_text():
                if time.monotonic() > deadline:
                    self.fail("worker never logged stage=result-dropped:\n"
                              + proxy.logger.all_text())
                time.sleep(0.02)

            caller_lines = [m for _lvl, m in proxy.logger.records
                            if "stage=CALLER_TIMEOUT" in m]
            dropped_lines = [m for _lvl, m in proxy.logger.records
                             if "stage=result-dropped" in m]
            self.assertEqual(len(caller_lines), 1)
            self.assertEqual(len(dropped_lines), 1,
                             "the worker must log the discarded result")

            # same request-id correlation
            caller_rid = caller_lines[0].split("rid=")[1].split(" ")[0]
            dropped_rid = dropped_lines[0].split("rid=")[1].split(" ")[0]
            self.assertEqual(caller_rid, dropped_rid,
                             "CALLER_TIMEOUT and result-dropped must "
                             "correlate by the same rid")

            # the worker produced the result AFTER the caller gave up
            self.assertGreater(self._ts(dropped_lines[0]),
                               self._ts(caller_lines[0]),
                               "result-dropped must happen after the "
                               "caller's timeout")

            # the worker remains responsive for the next call
            self.assertTrue(proxy._call("is_connected", MAC, timeout=2.0))
        finally:
            proxy.stop()


if __name__ == "__main__":
    unittest.main()
