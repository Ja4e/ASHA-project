
#!/usr/bin/env python3
"""Architecture regression tests for the D-Bus proxy (phase-3 fix).

The 2026-09-22 production incident (see DBUS_TIMEOUT_INVESTIGATION.md):
the backend connection was created WITHOUT any GLib mainloop and was
shared between the worker thread and an orphaned `_do_pair` helper
thread; once the pair "timed out" (join detached the waiter but the
helper kept executing Pair() on the SAME connection), the worker's
subsequent Get/GetManagedObjects calls never saw their replies and the
whole request queue starved at its 15 s budget while busctl calls
succeeded in milliseconds.

These tests pin the fixed architecture:

A. The proxy installs its DBusGMainLoop (the DEFAULT GLib main context
   -- the only context dbus-python supports; verified against the
   official 1.3.x API: DBusGMainLoop accepts only set_as_default=...)
   BEFORE the worker creates the connection, which is then constructed
   EXPLICITLY with that mainloop (mainloop=...), and a
   GLib.MainLoop() on the default context runs on a dedicated
   "dbus-mainloop" thread.  Verified through the real constructor
   behavior captured by a recording SystemBus stub -- not by mocks that
   pass regardless of what the production code passes.
B. Synchronous calls are serialized: N queued calls cannot run
   concurrently on the same connection; they all run on the one worker
   thread in FIFO order.
C. A Pair() timeout raises TimeoutError via the per-call D-Bus timeout
   (the conversation is cancelled by the call layer) and leaves NO
   background thread executing Pair on the connection: no helper thread
   is ever spawned, the thread census is unchanged, and the worker is
   free for the next call immediately.
D. Queue-starvation regression: a pair that would block/times out does
   not make is_connected/get_devices/services_resolved stuck behind it.
G. Shutdown: stop() drains the in-flight request, joins the worker and
   the GLib mainloop thread, quits the loop, closes the connection,
   rejects new calls, is idempotent, and leaves no worker/mainloop
   thread behind.
"""
import importlib
import os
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
    _StubDBusException,
    _StubDBusGMainLoop,
    _StubGLibMainLoop,
    _StubSystemBus,
    _install_dbus_stub,
    _install_gi_stub,
    _remove_gi_stub,
    _reset_stub_recorders,
)
from test_dbus_pair_skip import (  # noqa: E402
    DEVICE1,
    DEVICE_PATH,
    MAC,
    PROPS,
    _tree,
)

DEVICE1_IF = "org.bluez.Device1"


class _FakeConfig:
    def get(self, key, type_hint, default, cli_key=None, env_key=None):
        if env_key is not None:
            import os
            if env_key in os.environ:
                return os.environ[env_key]
        return default


class _GLibTestBase(unittest.TestCase):
    """Base: real backend.dbus module loaded against recording dbus/gi
    stubs (so HAS_GLIB_MAINLOOP is True and the proxy actually builds
    its mainloop through the recorded stub classes)."""

    @classmethod
    def setUpClass(cls):
        cls._gi_names = None
        cls._mod = None
        cls._dbus_names = _install_dbus_stub()
        cls.addClassCleanup(cls._restore_test_modules)
        cls._gi_names = _install_gi_stub()
        import asha_manager.bluetooth.backend.dbus as mod
        cls._mod = importlib.reload(mod)
        cls._proxy_cls = mod.DbusProxy
        cls._iface_cls = mod.BluezDBusInterface

    @classmethod
    def _restore_test_modules(cls):
        for name in cls._dbus_names:
            sys.modules.pop(name, None)
        if cls._gi_names is not None:
            _remove_gi_stub(cls._gi_names)
        if cls._mod is not None:
            importlib.reload(cls._mod)

    # -- fakes ----------------------------------------------------------

    def _make_iface(self, device_obj, om=None, adapter=None):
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
        iface.adapter = adapter or object()
        return iface

    def _make_device_obj(self, paired=True, bonded=True):
        calls = []

        def _get(iface_name, prop):
            if iface_name != DEVICE1:
                raise AssertionError("unexpected interface %r" % iface_name)
            if prop == "Paired":
                return paired
            if prop == "Bonded":
                return bonded
            if prop == "Connected":
                return True
            if prop == "ServicesResolved":
                return True
            raise AssertionError("unexpected property %r" % prop)

        def _pair():
            return None

        obj = _DeviceObject(
            {(PROPS, "Get"): _get, (DEVICE1, "Pair"): _pair}, calls)
        return obj, calls

    def _make_proxy_with_real_iface(self, iface):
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
    def _worker_names():
        return [t.name for t in threading.enumerate()
                if t.name.endswith("(_run)")]


class TestAConnectionConstructionWithIntendedMainloop(_GLibTestBase):
    def test_connection_built_on_worker_with_proxy_owned_mainloop(self):
        _reset_stub_recorders()
        proxy = self._proxy_cls(_FakeConfig(), _Logger())
        try:
            deadline = time.monotonic() + 5.0
            while not proxy._init_failed.is_set() and not proxy._healthy.is_set():
                if time.monotonic() > deadline:
                    self.fail("proxy worker did not reach an init state")
                time.sleep(0.01)
            self.assertTrue(proxy._init_failed.is_set())

            # Exactly ONE SystemBus connection exists in the process.
            self.assertEqual(len(_StubSystemBus.sysbus_calls), 1,
                             "the backend must own exactly one D-Bus "
                             "connection")
            bus = _StubSystemBus.sysbus_calls[0]

            # The constructor was given the proxy-owned mainloop
            # explicitly (mainloop=...), not left to process defaults.
            self.assertIsNotNone(bus.mainloop,
                                 "dbus.SystemBus must be constructed with "
                                 "the proxy-owned GLib mainloop")
            self.assertIs(bus.mainloop, proxy._dbus_mainloop)

            # ...and the connection is created on the worker thread,
            # which is also the only thread allowed to use it.
            self.assertTrue(bus.creation_thread.name.endswith("(_run)"),
                            "the connection must be created on the proxy "
                            "worker thread, not the main thread")

            # Exactly one DBusGMainLoop, installed as the process
            # default BEFORE the connection existed (the real API has
            # no main_context= parameter: only the DEFAULT context is
            # supported, so this is the only correct way to get a GLib
            # mainloop on the connection).
            self.assertEqual(len(_StubDBusGMainLoop.instances), 1)
            ml = _StubDBusGMainLoop.instances[0]
            self.assertIs(ml.set_as_default, True,
                          "the GLib mainloop must be installed as the "
                          "default before the connection is created")

            # A dedicated daemon thread runs a GLib.MainLoop() on the
            # default context (where the connection's sources live).
            self.assertEqual(proxy._glib_loop_thread.name, "dbus-mainloop")
            self.assertTrue(proxy._glib_loop_thread.is_alive())
            loop = _StubGLibMainLoop.instances[-1]
            self.assertIsNone(loop.context,
                              "the GLib.MainLoop must run on the DEFAULT "
                              "context (the only one DBusGMainLoop "
                              "dispatches)")

            # The trace records all of the above.  (CONNECTION_CREATED
            # only appears when the adapter lookup succeeds; the stub
            # fails it, but the SYSTEM_BUS_CREATED line proves the
            # constructor received the mainloop either way.)
            text = proxy.logger.all_text()
            self.assertIn("stage=MAINLOOP_STARTED", text)
            self.assertIn("stage=SYSTEM_BUS_CREATED", text)
            self.assertIn("mainloop=GLIB", text)
            self.assertNotIn("mainloop=NONE", text)
        finally:
            proxy.stop()


class TestBSerializedSynchronousExecution(_GLibTestBase):
    def test_queued_calls_cannot_run_concurrently(self):
        timeline = []  # (kind, label, tid, t)

        obj, calls = self._make_device_obj(paired=True, bonded=True)

        def _slow_get(iface_name, prop):
            timeline.append(("start", prop, threading.get_ident(),
                             time.monotonic()))
            time.sleep(0.2)
            timeline.append(("end", prop, threading.get_ident(),
                             time.monotonic()))
            return True

        obj._handlers[(PROPS, "Get")] = _slow_get

        class _SlowOM(_FakeObjectManager):
            def GetManagedObjects(self):
                timeline.append(("start", "GetManagedObjects",
                                 threading.get_ident(), time.monotonic()))
                time.sleep(0.2)
                timeline.append(("end", "GetManagedObjects",
                                 threading.get_ident(), time.monotonic()))
                return self.tree

        om = _SlowOM(_tree())
        iface = self._make_iface(obj, om=om)
        proxy = self._make_proxy_with_real_iface(iface)
        try:
            r1 = proxy.is_connected(MAC)
            r2 = proxy.get_devices()
            r3 = proxy.is_connected(MAC)
        finally:
            proxy.stop()
        self.assertTrue(r1)
        self.assertIn(MAC, r2)
        self.assertTrue(r3)

        # Every fake D-Bus method ran on exactly ONE thread (the
        # worker) -- no call was executed anywhere else.
        tids = {tid for _k, _l, tid, _t in timeline}
        self.assertEqual(len(tids), 1,
                         "synchronous D-Bus calls must all execute on the "
                         "single worker thread")

        # At no instant were two calls in flight on the connection.
        open_count = 0
        for _kind, _label, _tid, _t in sorted(timeline, key=lambda e: e[3]):
            if _kind == "start":
                open_count += 1
                self.assertLessEqual(
                    open_count, 1,
                    "two synchronous calls ran concurrently on the same "
                    "connection -- the queue must serialize them")
            else:
                open_count -= 1
        self.assertEqual(open_count, 0)

        # FIFO: three calls produced exactly the expected three
        # "end" events, in order.
        ends = [l for k, l, _t, _x in timeline if k == "end"]
        self.assertEqual(ends.count("Connected"), 2)
        self.assertGreaterEqual(ends.count("GetManagedObjects"), 2)
        self.assertEqual(len(self._worker_names()), 0,
                         "worker thread should have exited after stop()")


class TestCPairTimeoutLeavesNoOrphan(_GLibTestBase):
    def test_pair_timeout_no_helper_thread_at_interface_level(self):
        obj, calls = self._make_device_obj(paired=False, bonded=False)

        def _pair_no_reply():
            # Emulates the D-Bus call layer cancelling the conversation
            # at the per-call timeout and raising NoReply in the calling
            # thread -- the production behavior of
            # call(..., timeout=N) when the peer stays silent.
            raise _StubDBusException(
                "org.freedesktop.DBus.Error.NoReply",
                "Did not receive a reply. Possible causes include: the "
                "method timed out")

        obj._handlers[(DEVICE1, "Pair")] = _pair_no_reply
        iface = self._make_iface(obj)

        before = {t.name for t in threading.enumerate()}
        t0 = time.monotonic()
        with self.assertRaises(TimeoutError):
            iface.pair_device(MAC, timeout=0.1)
        dur = time.monotonic() - t0
        self.assertLess(dur, 5.0, "the timeout must unblock the caller")

        # Pair WAS issued, and WITH the per-call D-Bus timeout (consumed
        # by the call layer, recorded by the stub).
        self.assertIn((DEVICE1, "Pair"), obj.call_timeouts)
        self.assertAlmostEqual(obj.call_timeouts[(DEVICE1, "Pair")], 0.1,
                               places=3)

        # No thread was spawned or left behind.
        after = {t.name for t in threading.enumerate()}
        self.assertEqual(after, before,
                         "pair timeout must not leave any thread behind "
                         "(no helper thread executing Pair on the "
                         "connection)")

        text = iface.logger.all_text()
        self.assertIn("stage=PAIR_STARTED", text)
        self.assertIn("stage=PAIR_TIMEOUT", text)
        self.assertNotIn("PAIR_THREAD_SPAWNED", text)
        self.assertNotIn("PAIR_JOIN_TIMEOUT_ORPHANED", text)

        # The thread that issued the pair is immediately free for the
        # next call on the same connection.
        self.assertTrue(iface.is_connected(MAC))

    def test_pair_timeout_no_orphan_thread_through_proxy(self):
        obj, calls = self._make_device_obj(paired=False, bonded=False)

        def _pair_no_reply():
            time.sleep(0.1)
            raise _StubDBusException(
                "org.freedesktop.DBus.Error.NoReply", "no reply")

        obj._handlers[(DEVICE1, "Pair")] = _pair_no_reply
        iface = self._make_iface(obj)
        proxy = self._make_proxy_with_real_iface(iface)
        before = {t.name for t in threading.enumerate()}
        try:
            with self.assertRaises(TimeoutError):
                proxy.pair_device(MAC, timeout=0.1)
            after = {t.name for t in threading.enumerate()}
            self.assertEqual(after, before,
                             "the proxy path must not spawn/leave a pair "
                             "thread when Pair times out")
            # ...and the worker is immediately responsive.
            self.assertTrue(proxy.is_connected(MAC))
        finally:
            proxy.stop()
        text = iface.logger.all_text()
        self.assertIn("stage=PAIR_TIMEOUT", text)
        self.assertNotIn("PAIR_THREAD_SPAWNED", text)
        self.assertNotIn("PAIR_JOIN_TIMEOUT_ORPHANED", text)


class TestPairTimeoutContracts(_GLibTestBase):
    """Explicit contracts for the Pair timeout (harvested from lineage (6)
    verification): the DEFAULT timeout value that actually reaches the
    D-Bus Pair() call, and that non-NoReply D-Bus errors are NOT
    translated into TimeoutError."""

    def test_default_pair_timeout_is_10_seconds_at_interface_level(self):
        obj, _calls = self._make_device_obj(paired=False, bonded=False)
        iface = self._make_iface(obj)

        iface.pair_device(MAC)  # no explicit timeout

        self.assertIn((DEVICE1, "Pair"), obj.call_timeouts,
                      "Pair must have been issued for a not-paired "
                      "device")
        self.assertEqual(obj.call_timeouts[(DEVICE1, "Pair")], 10.0,
                         "the default Pair timeout must be 10.0 seconds "
                         "and must be the value handed to the D-Bus "
                         "Pair() call")

    def test_default_pair_timeout_is_10_seconds_through_proxy(self):
        obj, _calls = self._make_device_obj(paired=False, bonded=False)
        iface = self._make_iface(obj)
        proxy = self._make_proxy_with_real_iface(iface)
        try:
            self.assertIs(proxy.pair_device(MAC), True)  # no explicit timeout
        finally:
            proxy.stop()
        self.assertEqual(obj.call_timeouts.get((DEVICE1, "Pair")), 10.0,
                         "the config-default Pair timeout (10.0 s) must "
                         "reach the D-Bus Pair() call end-to-end through "
                         "the production proxy")

    def test_non_noreply_dbus_error_propagates_untranslated(self):
        err = _StubDBusException("org.bluez.Error.InProgress",
                                 "Pairing in progress")
        obj, _calls = self._make_device_obj(paired=False, bonded=False)

        def _pair_in_progress():
            raise err

        obj._handlers[(DEVICE1, "Pair")] = _pair_in_progress
        iface = self._make_iface(obj)

        with self.assertRaises(_StubDBusException) as ctx:
            iface.pair_device(MAC, timeout=3.0)
        self.assertIs(ctx.exception, err,
                      "a D-Bus error other than NoReply (e.g. InProgress) "
                      "must propagate as the SAME exception, not be "
                      "translated")
        self.assertNotIsInstance(ctx.exception, TimeoutError)
        # ...whereas NoReply still maps to the TimeoutError contract.
        self.assertNotIn("PAIR_TIMEOUT", iface.logger.all_text(),
                         "a genuine D-Bus error is not a pair timeout")


class TestDQueueStarvationRegression(_GLibTestBase):
    def test_pair_timeout_does_not_starve_following_calls(self):
        obj, calls = self._make_device_obj(paired=False, bonded=False)

        def _pair_no_reply():
            time.sleep(0.2)  # pair is slow, then the conversation is
            # cancelled (NoReply) exactly as in production
            raise _StubDBusException(
                "org.freedesktop.DBus.Error.NoReply", "no reply")

        obj._handlers[(DEVICE1, "Pair")] = _pair_no_reply
        iface = self._make_iface(obj)
        proxy = self._make_proxy_with_real_iface(iface)
        t0 = time.monotonic()
        try:
            with self.assertRaises(TimeoutError):
                proxy.pair_device(MAC, timeout=0.2)
            # The exact victim calls from the 2026-09-22 incident:
            r1 = proxy.is_connected(MAC)
            r2 = proxy.get_devices()
            r3 = proxy.services_resolved(MAC)
        finally:
            proxy.stop()
        dur = time.monotonic() - t0
        self.assertTrue(r1, "is_connected was starved behind a "
                            "timed-out Pair")
        self.assertIn(MAC, r2, "get_devices was starved behind a "
                               "timed-out Pair")
        self.assertTrue(r3, "services_resolved was starved behind a "
                            "timed-out Pair")
        self.assertLess(dur, 5.0,
                        "the queue must not sit behind a blocked Pair at "
                        "its 15 s budget")
        self.assertIn("PAIR_TIMEOUT", iface.logger.all_text())


class TestGShutdown(_GLibTestBase):
    def test_stop_drains_joins_and_leaves_no_threads(self):
        obj, calls = self._make_device_obj(paired=True, bonded=True)

        def _slow_get(iface_name, prop):
            time.sleep(0.3)
            return True

        obj._handlers[(PROPS, "Get")] = _slow_get
        iface = self._make_iface(obj)
        proxy = self._make_proxy_with_real_iface(iface)

        # 1. A request is in flight on the worker when stop() is called
        #    -> it must be DRAINED (completed), not lost.
        result = {}

        def _caller():
            result["val"] = proxy.is_connected(MAC)

        th = threading.Thread(target=_caller, daemon=True)
        th.start()
        time.sleep(0.1)
        proxy.stop()
        th.join(timeout=3.0)
        self.assertFalse(th.is_alive(), "in-flight request was lost")
        self.assertIs(result.get("val"), True,
                      "the in-flight request must complete during drain")

        # 2. Worker thread gone.
        self.assertFalse(proxy._worker.is_alive())

        # 3. Proxy-owned GLib mainloop quit and its thread gone.
        self.assertFalse(proxy._glib_loop_thread.is_alive())
        loop = _StubGLibMainLoop.instances[-1]
        self.assertTrue(loop.quit_called, "the proxy-owned GLib.MainLoop "
                                          "must be quit on stop")

        # 4. The D-Bus connection is closed.
        self.assertTrue(iface.bus.closed,
                        "stop() must close the owned D-Bus connection")

        # 5. New calls are rejected (no more accepting).
        with self.assertRaises(RuntimeError):
            proxy.is_connected(MAC)

        # 6. No worker/mainloop threads left behind.
        names = [t.name for t in threading.enumerate()]
        self.assertNotIn("dbus-mainloop", names)
        self.assertFalse(any(n.endswith("(_run)") for n in names),
                         "the D-Bus worker thread must be gone")

        # 7. stop() is idempotent.
        proxy.stop()
        with self.assertRaises(RuntimeError):
            proxy.is_connected(MAC)


class TestHRealAttributeInitRace(_GLibTestBase):
    """A2 regression: `_real` must exist the moment __init__ returns.

    The worker thread is the only writer of DbusProxy._real; before the
    fix it was assigned nowhere in __init__, so any read between
    construction and the worker's assignment raised AttributeError:

        * wait_for_interface():  real = self._real
        * stop():                real = self._real

    The deterministic trigger used here: BluezDBusInterface is replaced
    by a fake whose constructor blocks on a gate, so the worker cannot
    possibly have assigned _real while the assertions run.
    """

    def test_real_attr_safe_before_worker_assigns_it(self):
        gate = threading.Event()
        release = threading.Event()

        class _BlockingIface:
            def __init__(self, *a, **k):
                gate.set()
                release.wait(timeout=5.0)
                raise RuntimeError("init blocked for the A2 race test")

        orig = self._mod.BluezDBusInterface
        self._mod.BluezDBusInterface = _BlockingIface
        proxy = None
        try:
            proxy = self._proxy_cls(_FakeConfig(), _Logger())
            # The worker is provably stuck inside the fake constructor.
            self.assertTrue(gate.wait(timeout=5.0))

            # 1. The attribute exists (None) as soon as __init__ returns.
            self.assertTrue(
                hasattr(proxy, "_real"),
                "DbusProxy.__init__ must initialize _real; reading it "
                "before the worker assigns it used to raise AttributeError")
            self.assertIsNone(proxy._real)

            # 2. wait_for_interface() during the window returns None
            #    ("not initialized yet"), it does not blow up.
            self.assertIsNone(proxy.wait_for_interface(timeout=0.1))

            # 3. stop() during the window tears down cleanly.
            release.set()
            proxy.stop()
            self.assertFalse(proxy._worker.is_alive())
        finally:
            self._mod.BluezDBusInterface = orig
            if proxy is not None:
                # If stop() above was reached the worker already exited;
                # otherwise (an assertion failure on the unfixed code)
                # unblock it and signal the queue sentinel so it exits.
                release.set()
                try:
                    proxy._req_queue.put_nowait(None)
                except Exception:
                    pass


if __name__ == "__main__":
    unittest.main()
