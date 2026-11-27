
#!/usr/bin/env python3
"""Test F: advertising initialization no longer creates its own
mainloop-less D-Bus connection and no longer emits the missing-mainloop
export error.

Before the fix, `start_advertising` (main thread) did:

    dbus.mainloop.glib.DBusGMainLoop(set_as_default=True)   # after the
    bus = dbus.SystemBus()                                  # worker's
    ad_obj = Advertisement(bus, 0, settings)                # connection
    loop = GLib.MainLoop(); thread = Thread(loop.run)       # already
                                                            # exists

Defects: the second connection (for the export) had no mainloop bound to
the running loop (DBusGMainLoop got an implicit new MainContext while
GLib.MainLoop used the default one), so exporting raised
"Missing GLib mainloop" / lost the mainloop; and the process-wide
set_as_default made every other future connection depend on it.

Contract pinned here (real advertisement module, real DbusProxy,
recording stubs):

* the Advertisement object is exported on the BACKEND connection
  (the proxy-owned one, constructed with its GLib mainloop);
* NO second dbus.SystemBus() connection is created;
* NO additional DBusGMainLoop is constructed (the single one is the
  proxy's, installed at proxy init before the connection existed);
* RegisterAdvertisement executes on the backend WORKER thread
  (serialized with every other synchronous BlueZ call);
* start returns (ad_obj, None, None) -- the mainloop/thread are owned
  by the proxy, and stop_advertising must work with None loop/thread
  (unregisters via the proxy, removes the export, no crash);
* no "Missing GLib mainloop" (or any) error is logged.
"""
import importlib
import logging
import os
import sys
import threading
import time
import types
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from _bluez_stub import (  # noqa: E402
    _AdapterObject,
    _DeviceObject,
    _FakeBus,
    _FakeObjectManager,
    _Logger,
    _StubDBusException,
    _StubDBusGMainLoop,
    _StubGLibMainLoop,
    _StubServiceObject,
    _StubSystemBus,
    _install_dbus_stub,
    _install_gi_stub,
    _remove_gi_stub,
    _reset_stub_recorders,
)
from test_dbus_pair_skip import (  # noqa: E402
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


class _LoggingCapture(logging.Handler):
    def __init__(self):
        super().__init__()
        self.records = []

    def emit(self, record):
        self.records.append((record.levelname, record.getMessage()))

    @property
    def all_text(self):
        return "\n".join(m for _lvl, m in self.records)


class TestFAdvertisingBackendMainloop(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls._gi_names = None
        cls._mod = None
        cls._dbus_names = _install_dbus_stub()
        cls.addClassCleanup(cls._restore_test_modules)
        cls._gi_names = _install_gi_stub()
        import asha_manager.bluetooth.backend.dbus as mod
        cls._mod = importlib.reload(mod)
        import asha_manager.bluetooth.advertisement as adv_mod
        cls._adv = importlib.reload(adv_mod)

    @classmethod
    def _restore_test_modules(cls):
        for name in cls._dbus_names:
            sys.modules.pop(name, None)
        if cls._gi_names is not None:
            _remove_gi_stub(cls._gi_names)
        if cls._mod is not None:
            importlib.reload(cls._mod)
        import asha_manager.bluetooth.advertisement as adv_mod
        importlib.reload(adv_mod)

    def _make_iface(self):
        calls = []

        def _get(iface_name, prop):
            return True

        obj = _DeviceObject({(PROPS, "Get"): _get}, calls)
        bus = _FakeBus({DEVICE_PATH: obj})
        iface = self._mod.BluezDBusInterface.__new__(
            self._mod.BluezDBusInterface)
        iface._async_lock = threading.Lock()
        iface._pending_async = {}
        iface.config = _FakeConfig()
        iface.logger = _Logger()
        iface.bus = bus
        iface.device_manager = _FakeObjectManager(_tree())
        iface._scanning = False
        iface._device_paths = {}
        iface._device_paths_lock = threading.Lock()
        iface._path_miss_log = {}
        iface._char_paths = {}
        iface._char_paths_lock = threading.Lock()
        iface._ad_manager_iface = "org.bluez.LEAdvertisingManager1"
        iface.adapter = _AdapterObject(iface_adapter_calls := [])
        return iface, obj, iface_adapter_calls

    def _make_backend(self, iface):
        proxy = self._mod.DbusProxy(_FakeConfig(), _Logger())
        deadline = time.monotonic() + 5.0
        while not proxy._init_failed.is_set() and not proxy._healthy.is_set():
            if time.monotonic() > deadline:
                self.fail("proxy worker did not reach an init state")
            time.sleep(0.01)
        self.assertTrue(proxy._init_failed.is_set())
        proxy._real = iface
        proxy._init_failed.clear()

        backend = types.SimpleNamespace()
        backend._proxy = proxy
        backend.config = _FakeConfig()
        return backend, proxy

    @staticmethod
    def _settings():
        from asha_manager.config.settings import AdvertisementSettings
        return AdvertisementSettings(
            ad_path_base="/org/bluez/example/advertisement",
            ad_iface="org.bluez.LEAdvertisement1",
            ad_type="peripheral",
            volume_id="00001850-0000-1000-8000-00805F9B34FB",
            ad_local_name="ASHA Stream",
            ad_includes=["tx-power"],
        )

    def test_start_advertising_uses_backend_connection_and_mainloop(self):
        _reset_stub_recorders()
        iface, _obj, adapter_calls = self._make_iface()
        backend, proxy = self._make_backend(iface)
        try:
            ad_logger = logging.getLogger(
                "asha_manager.bluetooth.advertisement")
            cap = _LoggingCapture()
            ad_logger.addHandler(cap)
            try:
                ad_obj, loop, thread = self._adv.start_advertising(
                    self._settings(), backend, disable=False)
            finally:
                ad_logger.removeHandler(cap)
        finally:
            proxy.stop()

        self.assertIsNotNone(ad_obj, "advertising failed to start: %s"
                             % cap.all_text)
        self.assertIsNone(loop, "the GLib mainloop is owned by the D-Bus "
                                 "proxy -- advertising must not return its "
                                 "own loop")
        self.assertIsNone(thread, "advertising must not return its own "
                                  "mainloop thread")

        # No second SystemBus connection: exactly the worker's one.
        self.assertEqual(len(_StubSystemBus.sysbus_calls), 1,
                         "start_advertising must NOT create a second "
                         "D-Bus connection")

        # The export happened on the BACKEND connection, at the
        # configured object path.
        self.assertEqual(len(_StubServiceObject.exports), 1)
        conn, path = _StubServiceObject.exports[0]
        self.assertIs(conn, iface.bus,
                      "the Advertisement must be exported on the "
                      "proxy-owned (mainlooped) backend connection")
        self.assertEqual(path, "/org/bluez/example/advertisement0")

        # The GLib mainloop is still exactly the proxy's private one.
        self.assertEqual(len(_StubDBusGMainLoop.instances), 1,
                         "advertising must not construct another "
                         "DBusGMainLoop")
        self.assertIs(_StubDBusGMainLoop.instances[0].set_as_default, True,
                      "the mainloop is the proxy's, installed at proxy "
                      "init -- advertising must not touch it")

        # RegisterAdvertisement went through the worker thread.
        reg = [c for c in adapter_calls if c[1] == "RegisterAdvertisement"]
        self.assertEqual(len(reg), 1,
                         "RegisterAdvertisement must be issued exactly "
                         "once, via the proxy")
        self.assertEqual(str(reg[0][2][0]), "/org/bluez/example/"
                         "advertisement0")
        self.assertTrue(
            iface.adapter.threads and
            iface.adapter.threads[-1].endswith("(_run)"),
            "RegisterAdvertisement must execute on the backend worker "
            "thread, not the main thread")

        # No missing-mainloop (or any other) error.
        self.assertNotIn("Missing GLib mainloop", cap.all_text)
        errors = [m for lvl, m in cap.records if lvl in ("ERROR", "CRITICAL")]
        self.assertEqual(errors, [], "start_advertising logged errors: %s"
                         % cap.all_text)

    def test_stop_advertising_with_backend_owned_refs(self):
        _reset_stub_recorders()
        iface, _obj, adapter_calls = self._make_iface()
        backend, proxy = self._make_backend(iface)
        try:
            ad_obj, loop, thread = self._adv.start_advertising(
                self._settings(), backend, disable=False)
            self.assertIsNotNone(ad_obj)
            # Backend-owned refs are None: stop must still work.
            self._adv.stop_advertising(ad_obj, loop, thread, backend)
            # The export is removed and the backend connection is NOT
            # closed by stop_advertising (it belongs to the proxy).
            self.assertEqual(_StubServiceObject.exports, [],
                             "the export must be removed from the backend "
                             "connection")
            self.assertFalse(iface.bus.closed,
                             "stop_advertising must not close the proxy-"
                             "owned connection")
        finally:
            proxy.stop()

        unreg = [c for c in adapter_calls
                 if c[1] == "UnregisterAdvertisement"]
        self.assertEqual(len(unreg), 1,
                         "stop_advertising must unregister via the proxy")

    def test_failed_registration_rolls_back_export_and_preserves_error(self):
        _reset_stub_recorders()
        iface, _obj, _adapter_calls = self._make_iface()
        # Make RegisterAdvertisement fail with a distinctive D-Bus error.
        adapter = iface.adapter

        def _failing_call(iface_name, method, *args, **kwargs):
            kwargs.pop("_call_timeout", None)
            adapter.threads.append(threading.current_thread().name)
            adapter._calls.append((iface_name, method, args))
            if method == "RegisterAdvertisement":
                raise _StubDBusException(
                    "org.freedesktop.DBus.Error.Failed",
                    "ad-registration-boom-unique")
            return None

        adapter._call = _failing_call
        backend, proxy = self._make_backend(iface)
        ad_logger = logging.getLogger(
            "asha_manager.bluetooth.advertisement")
        cap = _LoggingCapture()
        ad_logger.addHandler(cap)
        try:
            res = self._adv.start_advertising(self._settings(), backend,
                                              disable=False)
            # 1. the failure is reported (no partial success tuple)
            self.assertEqual(res, (None, None, None),
                             "a failed RegisterAdvertisement must report "
                             "failure")
            # 2. the export was rolled back -- nothing left on the
            #    backend connection
            self.assertEqual(_StubServiceObject.exports, [],
                             "a failed RegisterAdvertisement must not "
                             "leave the exported advertisement behind")
            # 3. the backend's long-lived mainloop was NOT touched
            #    (checked while the proxy is still alive: proxy.stop()
            #    legitimately quits the loop afterwards)
            loop = _StubGLibMainLoop.instances[-1]
            self.assertFalse(loop.quit_called,
                             "advertising failure must not quit the "
                             "backend's long-lived D-Bus mainloop")
            self.assertEqual(len(_StubDBusGMainLoop.instances), 1,
                             "no second mainloop may be created on "
                             "failure")
        finally:
            ad_logger.removeHandler(cap)
            proxy.stop()

        # 4. the ORIGINAL registration error remains observable
        self.assertIn("ad-registration-boom-unique", cap.all_text,
                      "the original registration error must be reported: "
                      "%s" % cap.all_text)
        self.assertIn("Failed to start advertising", cap.all_text)

    def test_backend_still_functional_after_failed_advertising(self):
        _reset_stub_recorders()
        iface, _obj, _adapter_calls = self._make_iface()
        adapter = iface.adapter

        def _failing_call(iface_name, method, *args, **kwargs):
            kwargs.pop("_call_timeout", None)
            if method == "RegisterAdvertisement":
                raise _StubDBusException(
                    "org.freedesktop.DBus.Error.Failed", "ad-boom")
            return None

        adapter._call = _failing_call
        backend, proxy = self._make_backend(iface)
        try:
            res = self._adv.start_advertising(self._settings(), backend,
                                              disable=False)
            self.assertEqual(res, (None, None, None))
            # The long-lived loop thread and worker survived, and the
            # backend still services calls after the failed attempt.
            self.assertTrue(proxy._glib_loop_thread.is_alive(),
                            "the dbus-mainloop thread must survive an "
                            "advertising failure")
            self.assertTrue(proxy._worker.is_alive())
            self.assertTrue(proxy.is_connected(MAC),
                            "the backend must remain fully functional "
                            "after a failed advertising attempt")
        finally:
            proxy.stop()


if __name__ == "__main__":
    unittest.main()
