"""H: native Device1 property reads carry an explicit reply deadline.

Before: ``is_connected`` (Get Connected), ``get_device_property`` (Get),
the manual-pair pre-submission ``GetAll`` and the ``pair_device``
Paired/Bonded reads passed no ``timeout=``, so each could block its
worker for the ~25 s libdbus default.  Each read now passes
``DBusOperationSettings.default_reply_deadline()`` -- the existing
ordinary reply deadline (DBUS.CALL_TIMEOUT x DBUS.ASYNC_WIRE_BUDGET_FRACTION,
capped by DBUS.ASYNC_WIRE_TIMEOUT_CAP); no new setting.

A read that times out raises the same DBusException every other read
failure raises (dbus-python: org.freedesktop.DBus.Error.NoReply) and goes
through the call site's existing handler: never a success.
(The pair_device matrix lives in test_dbus_pair_skip.TestPairStateMatrix.)
"""
import importlib
import os
import sys
import threading
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from _bluez_stub import (  # noqa: E402
    _DeviceObject,
    _FakeBus,
    _FakeObjectManager,
    _install_dbus_stub,
    _Logger,
    _StubDBusException,
)

MAC = "0A:0B:0C:0D:0E:10"
DEVICE_PATH = "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_41"
ADAPTER = "/org/bluez/hci0"
DEVICE1 = "org.bluez.Device1"
PROPS = "org.freedesktop.DBus.Properties"
NO_REPLY = "org.freedesktop.DBus.Error.NoReply"


def _tree():
    return {
        ADAPTER: {"org.bluez.Adapter1": {"Address": "0A:0B:0C:0D:0E:02"}},
        DEVICE_PATH: {DEVICE1: {"Address": MAC, "Connected": True}},
    }


def _timeout_exc():
    return _StubDBusException(NO_REPLY, "Did not receive a reply")


class _Base(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls._stub_names = _install_dbus_stub()
        import asha_manager.bluetooth.backend.dbus as mod
        cls._mod = importlib.reload(mod)
        cls._iface_cls = mod.BluezDBusInterface
        from asha_manager.config.settings import DBusOperationSettings
        cls._settings_cls = DBusOperationSettings

    @classmethod
    def tearDownClass(cls):
        for name in cls._stub_names:
            sys.modules.pop(name, None)
        importlib.reload(cls._mod)

    def _make_iface(self, handlers):
        calls = []
        obj = _DeviceObject(handlers, calls)
        iface = self._iface_cls.__new__(self._iface_cls)
        iface.config = None
        iface.logger = _Logger()
        iface.bus = _FakeBus({DEVICE_PATH: obj})
        iface.device_manager = _FakeObjectManager(_tree())
        iface._scanning = False
        iface._device_paths = {}
        iface._device_paths_lock = threading.Lock()
        iface._path_miss_log = {}
        iface._char_paths = {}
        iface._char_paths_lock = threading.Lock()
        iface.adapter = object()
        # Non-default budget so the asserted value can only come from the
        # settings formula: min(cap 10.0, 4.0 x 0.5) = 2.0.
        iface._op_settings = self._settings_cls(
            call_timeout=4.0, async_wire_budget_fraction=0.5,
            async_wire_timeout_cap=10.0)
        return iface, obj, calls

    EXPECTED = 2.0


class TestIsConnectedDeadline(_Base):
    def test_connected_read_has_deadline(self):
        iface, obj, _ = self._make_iface({(PROPS, "Get"): True})
        self.assertIs(iface.is_connected(MAC), True)
        self.assertEqual(obj.call_timeouts[(PROPS, "Get")], self.EXPECTED)

    def test_connected_read_timeout_is_not_success(self):
        iface, obj, _ = self._make_iface({(PROPS, "Get"): _timeout_exc()})
        self.assertIs(iface.is_connected(MAC), False)
        self.assertEqual(obj.call_timeouts[(PROPS, "Get")], self.EXPECTED)


class TestGetDevicePropertyDeadline(_Base):
    def test_property_read_has_deadline(self):
        iface, obj, _ = self._make_iface({(PROPS, "Get"): True})
        self.assertIs(iface.get_device_property(MAC, "ServicesResolved"), True)
        self.assertEqual(obj.call_timeouts[(PROPS, "Get")], self.EXPECTED)

    def test_property_read_timeout_is_not_success(self):
        iface, obj, _ = self._make_iface({(PROPS, "Get"): _timeout_exc()})
        self.assertIsNone(iface.get_device_property(MAC, "ServicesResolved"))
        self.assertEqual(obj.call_timeouts[(PROPS, "Get")], self.EXPECTED)


class TestManualPairGetAllDeadline(_Base):
    def _begin(self, get_all):
        iface, obj, calls = self._make_iface({(PROPS, "GetAll"): get_all})
        iface._adapter_is_ready = lambda: True
        iface._service_name = "org.bluez"
        outcomes = []
        iface.begin_manual_pair_device(MAC, lambda *a: outcomes.append(a))
        return iface, obj, calls, outcomes

    def test_manual_pair_getall_timeout_is_not_success(self):
        iface, obj, calls, outcomes = self._begin(_timeout_exc())
        self.assertEqual(obj.call_timeouts[(PROPS, "GetAll")], self.EXPECTED)
        self.assertEqual(outcomes, [("unreadable-state", None)])
        self.assertEqual([c for c in calls if c[1] in ("Pair", "Connect")], [],
                         "a timed-out state read must submit neither Pair nor Connect")
        self.assertTrue(iface.logger.find(
            "pre-submission target check failed; no Pair/Connect submitted"))

    def test_manual_pair_getall_has_deadline(self):
        # Absent "Paired" -> existing fail-closed early exit; the read
        # itself already carried the deadline.
        _iface, obj, _calls, outcomes = self._begin({})
        self.assertEqual(obj.call_timeouts[(PROPS, "GetAll")], self.EXPECTED)
        self.assertEqual(outcomes, [("unreadable-state", None)])


class TestDefaultReplyDeadline(unittest.TestCase):
    def test_formula_and_bound(self):
        from asha_manager.config.settings import DBusOperationSettings
        self.assertEqual(DBusOperationSettings().default_reply_deadline(), 10.0)
        s = DBusOperationSettings(call_timeout=20.0, async_wire_budget_fraction=0.25,
                                  async_wire_timeout_cap=10.0)
        self.assertEqual(s.default_reply_deadline(), 5.0)
        s = DBusOperationSettings(call_timeout=3.0, async_wire_budget_fraction=1.0,
                                  async_wire_timeout_cap=100.0)
        self.assertEqual(s.default_reply_deadline(), 3.0,
                         "never above CALL_TIMEOUT, the proxy caller wait")


if __name__ == "__main__":
    unittest.main()

