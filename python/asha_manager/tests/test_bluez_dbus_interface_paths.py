#!/usr/bin/env python3
"""Regression tests for BluezDBusInterface device-path resolution.

Real-hardware failure pinned here: the hearing aid 0A:0B:0C:0D:0E:10 is
exported by BlueZ at /org/bluez/hci0/dev_0A_0B_0C_0D_0E_98 -- the Device1
object-path suffix does NOT equal the address (BlueZ keeps the suffix of
the original pairing while Device1.Address carries the current address).

Every org.bluez.Device1 operation must therefore resolve the object path
via org.freedesktop.DBus.ObjectManager.GetManagedObjects(), matching the
org.bluez.Device1.Address property, and use the object path BlueZ itself
reports -- never a /org/bluez/<hci>/dev_<MAC> reconstruction.

The python `dbus` bindings are not installed in every environment (nor in
this sandbox), so the tests install a minimal `dbus` stub module and
reload the backend: the REAL BluezDBusInterface class executes with only
the bus mocked.  The stub is removed afterwards so the rest of the suite
still sees the production "D-Bus not available" state.
"""
import importlib
import os
import sys
import threading
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from _bluez_stub import (  # noqa: E402  (shared python-dbus stub + fakes)
    _AdapterObject,
    _DeviceObject,
    _FakeBus,
    _FakeObjectManager,
    _Logger,
    _MissingObject,
    _StubDBusException,
    _install_dbus_stub,
)

MAC = "0A:0B:0C:0D:0E:10"
REAL_OBJECT_PATH = "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_98"
UNRELATED_PATH = "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_D3"
UNRELATED_ADDR = "0A:0B:0C:0D:0E:D3"
ADAPTER_PATH = "/org/bluez/hci0"
PROPS = "org.freedesktop.DBus.Properties"
DEVICE1 = "org.bluez.Device1"
UNKNOWN_OBJECT = "org.freedesktop.DBus.Errors.UnknownObject"


# The python-dbus stub, fake bus objects and the logger were moved to
# tests/_bluez_stub.py so the GATT-fallback tests share identical fake
# semantics (imported below).


def _real_tree(connected=True, services_resolved=True, address=MAC,
               device_path=REAL_OBJECT_PATH):
    """The REAL-world GetManagedObjects shape: adapter + unrelated device
    + the hearing aid whose object path differs from its address."""
    return {
        ADAPTER_PATH: {"org.bluez.Adapter1": {"Address": "0A:0B:0C:0D:0E:01"}},
        UNRELATED_PATH: {"org.bluez.Device1": {
            "Address": UNRELATED_ADDR, "Connected": False}},
        device_path: {"org.bluez.Device1": {
            "Address": address,
            "Connected": connected,
            "ServicesResolved": services_resolved,
            "UUIDs": ["0000fdf0-0000-1000-8000-00805f9b34fb"]}},
    }


# ---------------------------------------------------------------------
# Test cases
# ---------------------------------------------------------------------

class _BluezInterfaceTestBase(unittest.TestCase):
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
        importlib.reload(cls._mod)  # restore production HAS_DBUS=False

    def _make_iface(self, tree=None, device_objects=None):
        tree = tree if tree is not None else _real_tree()
        om = _FakeObjectManager(tree)
        iface = self._iface_cls.__new__(self._iface_cls)
        iface.config = None
        iface.logger = _Logger()
        iface.bus = _FakeBus(device_objects or {})
        iface.device_manager = om
        iface._scanning = False
        iface._device_paths = {}
        iface._device_paths_lock = threading.Lock()
        iface._path_miss_log = {}
        iface.adapter = _AdapterObject([])
        return iface, om


class TestResolveDevicePath(_BluezInterfaceTestBase):
    def test_real_failure_resolves_suffix_that_differs_from_address(self):
        """THE regression: resolve('0A:0B:0C:0D:0E:10') must return
        /org/bluez/hci0/dev_0A_0B_0C_0D_0E_98 -- and NOT
        /org/bluez/hci0/dev_0A_0B_0C_0D_0E_10."""
        iface, _ = self._make_iface()
        self.assertEqual(iface.resolve_device_path(MAC), REAL_OBJECT_PATH)
        self.assertNotEqual(iface.resolve_device_path(MAC),
                            "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_10")

    def test_current_hardware_shape_resolves_53_suffix(self):
        """2026-09-21 run: the same aid now exports at
        /org/bluez/hci0/dev_0A_0B_0C_0D_0E_03 (the object-path suffix is
        the address under which the object was FIRST created; the aid's
        RPA/identity has since rotated to 0A:0B:0C:0D:0E:10).  The
        Device1.Address matcher must keep following the address, and the
        path suffix must never be assumed equal to it."""
        current_path = "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_03"
        iface, _ = self._make_iface(tree=_real_tree(device_path=current_path))
        self.assertEqual(iface.resolve_device_path(MAC), current_path)
        self.assertNotEqual(iface.resolve_device_path(MAC),
                            "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_10")

    def test_multiple_devices_only_the_address_match_is_used(self):
        """The unrelated 46:F5:... device must never be selected for the
        target address (and vice versa)."""
        iface, _ = self._make_iface()
        self.assertEqual(iface.resolve_device_path(MAC), REAL_OBJECT_PATH)
        self.assertIsNone(iface.resolve_device_path("AA:BB:CC:DD:EE:FF"))
        # The unrelated device resolves to ITS OWN path only.
        self.assertEqual(iface.resolve_device_path(UNRELATED_ADDR),
                         UNRELATED_PATH)

    def test_normal_path_suffix_equals_address(self):
        """The classic shape keeps working through the SAME Address
        matcher (no suffix-specific code path)."""
        classic = "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_10"
        iface, _ = self._make_iface(tree=_real_tree(device_path=classic))
        self.assertEqual(iface.resolve_device_path(MAC), classic)

    def test_unknown_address_returns_none(self):
        iface, om = self._make_iface()
        self.assertIsNone(iface.resolve_device_path("AA:BB:CC:DD:EE:FF"))
        # Misses are re-resolved (never negative-cached), so a later
        # appearing device is found immediately.
        self.assertIsNone(iface.resolve_device_path("AA:BB:CC:DD:EE:FF"))
        self.assertEqual(om.calls, 2)

    def test_case_insensitive_address_match(self):
        iface, _ = self._make_iface(tree=_real_tree(address="0A:0B:0C:0D:0E:10"))
        self.assertEqual(iface.resolve_device_path(MAC), REAL_OBJECT_PATH)
        iface2, _ = self._make_iface()
        self.assertEqual(iface2.resolve_device_path("0A:0B:0C:0D:0E:10"),
                         REAL_OBJECT_PATH)

    def test_non_device_objects_are_ignored(self):
        tree = {ADAPTER_PATH: {"org.bluez.Adapter1": {"Address": "0A:0B:0C:0D:0E:01"}}}
        iface, _ = self._make_iface(tree=tree)
        self.assertIsNone(iface.resolve_device_path(MAC))

    def test_resolution_is_cached_per_address(self):
        iface, om = self._make_iface()
        self.assertEqual(iface.resolve_device_path(MAC), REAL_OBJECT_PATH)
        self.assertEqual(iface.resolve_device_path(MAC), REAL_OBJECT_PATH)
        self.assertEqual(om.calls, 1, "the resolution must be cached")

    def test_get_managed_objects_failure_is_none(self):
        iface, _ = self._make_iface()
        iface.device_manager = None  # resolution cannot even be attempted
        self.assertIsNone(iface.resolve_device_path(MAC))

    def test_invalid_addresses_return_none(self):
        iface, _ = self._make_iface()
        for bad in ("", None, "   ", 12345):
            self.assertIsNone(iface.resolve_device_path(bad))

    def test_address_match_accepts_path_suffix_of_a_different_device(self):
        """Dummy experiment: Device1.Address 0A:0B:0C:0D:0E:10 lives at
        /org/bluez/hci0/dev_0A_0B_0C_0D_0E_29.  The suffix is a
        different device's MAC; Address matching must still accept it.
        """
        path = "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_29"
        iface, _ = self._make_iface(tree=_real_tree(device_path=path))
        self.assertEqual(iface.resolve_device_path(MAC), path)

    def test_suffix_without_address_match_is_rejected(self):
        """Path /org/bluez/hci0/dev_0A_0B_0C_0D_0E_41 whose Device1.Address
        is 0A:0B:0C:0D:0E:41 must NOT be returned for target
        0A:0B:0C:0D:0E:10 -- never match by suffix alone.
        """
        path = "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_41"
        tree = {
            ADAPTER_PATH: {"org.bluez.Adapter1": {"Address": "0A:0B:0C:0D:0E:01"}},
            path: {"org.bluez.Device1": {
                "Address": "0A:0B:0C:0D:0E:41", "Connected": False}},
        }
        iface, _ = self._make_iface(tree=tree)
        self.assertIsNone(iface.resolve_device_path(MAC))


class TestDeviceOpsUseResolvedPath(_BluezInterfaceTestBase):
    def _device_at(self, calls, connected=True, services_resolved=True):
        return _DeviceObject({
            (PROPS, "Get"): lambda iface, prop: {
                "Connected": connected,
                "ServicesResolved": services_resolved}.get(
                prop, _StubDBusException("org.freedesktop.DBus.Errors.InvalidArgs",
                                         "No such property %s" % prop)),
        }, calls)

    def test_services_resolved_reads_the_resolved_object_path(self):
        calls = []
        iface, om = self._make_iface(
            device_objects={REAL_OBJECT_PATH: self._device_at(calls)})
        self.assertIs(iface.services_resolved(MAC), True)
        self.assertEqual(calls[0][:2], (PROPS, "Get"))
        self.assertEqual(om.calls, 1)

    def test_connected_property_is_read_independently_of_services_resolved(self):
        """Connected and ServicesResolved are separate Device1 properties;
        both must be readable against the resolved path."""
        calls = []
        iface, _ = self._make_iface(device_objects={
            REAL_OBJECT_PATH: self._device_at(
                calls, connected=True, services_resolved=False)})
        self.assertIs(iface.is_connected(MAC), True)
        self.assertIs(iface.services_resolved(MAC), False)

    def test_connect_device_uses_the_resolved_object_path(self):
        calls = []
        dev = _DeviceObject({(DEVICE1, "Connect"): lambda: None}, calls)
        iface, _ = self._make_iface(device_objects={REAL_OBJECT_PATH: dev})
        self.assertIs(iface.connect_device(MAC), True)
        self.assertIn((DEVICE1, "Connect", ()), calls)

    def test_disconnect_device_uses_the_resolved_object_path(self):
        calls = []
        dev = _DeviceObject({(DEVICE1, "Disconnect"): lambda: None}, calls)
        iface, _ = self._make_iface(device_objects={REAL_OBJECT_PATH: dev})
        iface.disconnect_device(MAC)
        self.assertIn((DEVICE1, "Disconnect", ()), calls)

    def test_trust_device_uses_the_resolved_object_path(self):
        calls = []
        dev = _DeviceObject({
            (PROPS, "Set"): lambda iface, prop, val: None}, calls)
        iface, _ = self._make_iface(device_objects={REAL_OBJECT_PATH: dev})
        iface.trust_device(MAC)
        self.assertIn((PROPS, "Set", (DEVICE1, "Trusted", True)), calls)

    def test_pair_device_uses_the_resolved_object_path(self):
        calls = []
        # A readable "not paired, not bonded" state: since item 57 an
        # unreadable pairing state no longer falls through to Pair().
        dev = _DeviceObject({
            (DEVICE1, "Pair"): lambda: True,
            (PROPS, "Get"): lambda iface, prop: False}, calls)
        iface, _ = self._make_iface(device_objects={REAL_OBJECT_PATH: dev})
        self.assertIs(iface.pair_device(MAC, timeout=2.0), True)
        self.assertIn((DEVICE1, "Pair", ()), calls)

    def test_remove_device_passes_the_resolved_object_path_to_the_adapter(self):
        iface, _ = self._make_iface()
        adapter_calls = iface.adapter._calls
        iface.remove_device(MAC)
        self.assertEqual(len(adapter_calls), 1)
        self.assertEqual(adapter_calls[0][:2],
                         ("org.bluez.Adapter1", "RemoveDevice"))
        self.assertEqual(str(adapter_calls[0][2][0]), REAL_OBJECT_PATH)

    def test_remove_device_forgets_the_cached_resolution(self):
        iface, om = self._make_iface()
        self.assertEqual(iface.resolve_device_path(MAC), REAL_OBJECT_PATH)
        iface.remove_device(MAC)
        # Next resolution must hit GetManagedObjects again (cache was
        # forgotten): a re-paired device may live under a new suffix.
        self.assertEqual(iface.resolve_device_path(MAC), REAL_OBJECT_PATH)
        self.assertEqual(om.calls, 2)

    # -- absent-object behaviour -----------------------------------------

    def test_connect_device_without_device_returns_false(self):
        iface, _ = self._make_iface(tree={})
        self.assertIs(iface.connect_device(MAC), False)

    def test_is_connected_without_device_returns_false(self):
        iface, _ = self._make_iface(tree={})
        self.assertIs(iface.is_connected(MAC), False)

    def test_services_resolved_without_device_returns_none(self):
        iface, _ = self._make_iface(tree={})
        self.assertIsNone(iface.services_resolved(MAC))

    def test_remove_device_without_device_is_a_logged_noop(self):
        iface, _ = self._make_iface(tree={})
        iface.remove_device(MAC)  # must not raise
        self.assertIn("no Device1 object", iface.logger.all_text())

    def test_trust_device_without_device_raises(self):
        iface, _ = self._make_iface(tree={})
        with self.assertRaises(RuntimeError):
            iface.trust_device(MAC)

    def test_pair_device_without_device_raises(self):
        iface, _ = self._make_iface(tree={})
        with self.assertRaises(RuntimeError):
            iface.pair_device(MAC)

    # -- stale cache handling --------------------------------------------

    def test_stale_cached_path_is_dropped_on_unknown_object(self):
        """Device re-paired under a NEW suffix while the app held the old
        resolution: the failed Connect must drop the cache, re-resolve
        within the same call, and connect through the device's new path."""
        iface, om = self._make_iface(
            device_objects={REAL_OBJECT_PATH: _MissingObject(REAL_OBJECT_PATH)})
        self.assertEqual(iface.resolve_device_path(MAC), REAL_OBJECT_PATH)

        # The device moves: new object path, same address.  The old path
        # now 404s on every call.
        new_path = "/org/bluez/hci0/dev_77_77_77_77_77_77"
        new_calls = []
        new_dev = _DeviceObject({(DEVICE1, "Connect"): lambda: None}, new_calls)
        iface.device_manager.tree = _real_tree(device_path=new_path)
        iface.bus._objects = {
            new_path: new_dev,
            REAL_OBJECT_PATH: _MissingObject(REAL_OBJECT_PATH),
        }

        self.assertIs(iface.connect_device(MAC), True)
        self.assertIn((DEVICE1, "Connect", ()), new_calls)
        self.assertEqual(om.calls, 2,
                         "the stale cache must have been dropped and "
                         "re-resolved after the UnknownObject failure")
        self.assertEqual(iface.resolve_device_path(MAC), new_path)

    def test_non_missing_object_errors_keep_the_cached_path(self):
        """Only UnknownObject may invalidate a resolution -- a transient
        bus error must not force a GetManagedObjects round-trip."""
        iface, om = self._make_iface()
        self.assertEqual(iface.resolve_device_path(MAC), REAL_OBJECT_PATH)
        boom = _DeviceObject({
            (DEVICE1, "Connect"): _StubDBusException(
                "org.freedesktop.DBus.Errors.ConnectionRefused", "busy")},
            [])
        iface.bus._objects[REAL_OBJECT_PATH] = boom
        self.assertIs(iface.connect_device(MAC), False)
        self.assertEqual(om.calls, 1,
                         "a non-missing-object error must not re-resolve")
        self.assertEqual(iface.resolve_device_path(MAC), REAL_OBJECT_PATH)


if __name__ == "__main__":
    unittest.main()
