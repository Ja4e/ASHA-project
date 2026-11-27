#!/usr/bin/env python3
"""Regression tests for the MAC-based D-Bus GATT write fallback.

Real-hardware evidence pinned here: the hearing aid 0A:0B:0C:0D:0E:10 is
exported by BlueZ at /org/bluez/hci0/dev_0A_0B_0C_0D_0E_98 -- the
object-path suffix is NOT the address, and BOTH the Device1 object and
every GattCharacteristic1 under it can move to a NEW suffix after a
reconnect (Connection 1: dev_66_58_.../service0010/char0011;
Connection 2: dev_AA_BB_CC_DD_EE_FF/service0010/char0011).

Contract:

* Application-level GATT identity = (Bluetooth MAC, UUID).  Callers
  never supply or know object paths.
* Characteristic object paths are ephemeral BlueZ state, resolved from
  org.freedesktop.DBus.ObjectManager.GetManagedObjects():
  Device1.Address selects the device; GattCharacteristic1.UUID (plus
  the Service -> Device parent chain) selects the characteristic.
  No path is ever constructed from the MAC.
* A cached characteristic path is used only while it answers.  A
  stale/missing-object error invalidates it, triggers ONE
  re-resolution and ONE retry -- never a loop.
* A valid cached path writes WITHOUT any GetManagedObjects round-trip.

The REAL BluezDBusInterface/DBusBackend classes execute against the
shared python-dbus stub (tests/_bluez_stub.py); the stub is removed
afterwards so the rest of the suite still sees the production
"D-Bus not available" state.
"""
import importlib
import os
import sys
import threading
import time
import unittest
from unittest.mock import patch

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from _bluez_stub import (
    _DeviceObject,
    _FakeBus,
    _FakeObjectManager,
    _Logger,
    _install_dbus_stub,
)

MAC = "0A:0B:0C:0D:0E:10"
REAL_DEVICE = "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_98"
NEW_DEVICE = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF"
OTHER_MAC = "11:22:33:44:55:66"
OTHER_DEVICE = "/org/bluez/hci0/dev_11_22_33_44_55_66"
ADAPTER = "/org/bluez/hci0"

# The config GATT volume characteristic UUID (GATT.VOLUME_ID) and a
# second ASHA-area UUID used as a decoy.
UUID = "00e4ca9e-ab14-41e4-8823-f9e70c7e91df"
UUID_DECOY = "0000fd00-0000-1000-8000-00805f9b34fb"

GATT1 = "org.bluez.GattCharacteristic1"
DEVICE1 = "org.bluez.Device1"
UNKNOWN_OBJECT = "org.freedesktop.DBus.Errors.UnknownObject"
NOT_CONNECTED = "org.bluez.Error.NotConnected"


def _char_path(device, num="0011", svc="service0010"):
    return "%s/%s/char%s" % (device, svc, num)


def _make_tree(device_path, address, chars):
    """BlueZ-shaped managed objects: adapter + device + its GATT
    hierarchy.  `chars` = [(char_path, uuid)]; every characteristic gets
    a parent GattService1 whose Device property points back at the
    device (the BlueZ-native ownership chain)."""
    tree = {ADAPTER: {"org.bluez.Adapter1": {"Address": "0A:0B:0C:0D:0E:01"}}}
    tree[device_path] = {DEVICE1: {
        "Address": address,
        "Connected": True,
        "ServicesResolved": True,
        "UUIDs": ["0000fdf0-0000-1000-8000-00805f9b34fb"],
    }}
    for char_p, uuid in chars:
        svc_p = char_p.rsplit("/char", 1)[0]
        tree.setdefault(svc_p, {})["org.bluez.GattService1"] = {
            "UUID": uuid, "Device": device_path}
        tree[char_p] = {GATT1: {"UUID": uuid, "Service": svc_p}}
    return tree


def _write_object(results=None):
    """A GattCharacteristic1 proxy recording WriteValue calls.

    `results`: list of per-call outcomes -- None = success, or an
    Exception instance to raise.  None/empty = always succeed.

    Returns (object, payload_calls) where payload_calls holds the list
    of written byte payloads (the object's own call records stay on
    object._calls)."""
    calls = []

    def _handler(payload, options):
        calls.append(list(payload))
        if results:
            outcome = results.pop(0)
            if isinstance(outcome, Exception):
                raise outcome
        return None

    return _DeviceObject({(GATT1, "WriteValue"): _handler}, []), calls


class _GattFallbackTestBase(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls._stub_names = _install_dbus_stub()
        import asha_manager.bluetooth.backend.dbus as mod
        cls._mod = importlib.reload(mod)
        cls._iface_cls = mod.BluezDBusInterface
        cls._backend_cls = mod.DBusBackend

    @classmethod
    def tearDownClass(cls):
        for name in cls._stub_names:
            sys.modules.pop(name, None)
        importlib.reload(cls._mod)  # restore production HAS_DBUS=False

    def _make_iface(self, tree, bus_objects=None):
        om = _FakeObjectManager(tree)
        iface = self._iface_cls.__new__(self._iface_cls)
        iface.config = None
        iface.logger = _Logger()
        iface.bus = _FakeBus(bus_objects or {})
        iface.device_manager = om
        iface._scanning = False
        iface._device_paths = {}
        iface._device_paths_lock = threading.Lock()
        iface._path_miss_log = {}
        iface._char_paths = {}
        iface._char_paths_lock = threading.Lock()
        iface.adapter = _FakeAdapter()
        return iface, om


class _FakeAdapter:
    def __init__(self):
        self._calls = []

    def _call(self, *a):
        self._calls.append(a)


class TestCharacteristicResolution(_GattFallbackTestBase):
    def test_resolves_device_whose_path_differs_from_address(self):
        """THE regression: address 0A:0B:0C:0D:0E:10 lives at
        dev_0A_0B_0C_0D_0E_98.  The write must land on the
        characteristic under the REAL path -- a dev_0A_0B_0C_0D_0E_10
        construction would 404 and fail this test."""
        char_p = _char_path(REAL_DEVICE)
        tree = _make_tree(REAL_DEVICE, MAC, [(char_p, UUID)])
        char_obj, calls = _write_object()
        iface, om = self._make_iface(
            tree, bus_objects={char_p: char_obj})

        self.assertIs(iface.gatt_write(MAC, UUID, "0xff"), True)
        self.assertEqual(calls, [[0xFF]])
        self.assertEqual(om.calls, 1,
                         "exactly one GetManagedObjects for the resolution")
        self.assertEqual(iface.resolve_characteristic_path(MAC, UUID), char_p)
        # The write went to the object BlueZ exported -- and the only
        # object probed on the bus is that characteristic (any attempt
        # against a constructed dev_60_... path would have hit a
        # MissingObject and failed the write).
        self.assertIn((GATT1, "WriteValue"), [c[:2] for c in char_obj._calls])

    def test_selects_the_characteristic_matching_the_uuid(self):
        """Two characteristics under the same device: only the one whose
        GattCharacteristic1.UUID matches is written."""
        target_p = _char_path(REAL_DEVICE, "0021", "service0020")
        decoy_p = _char_path(REAL_DEVICE, "0011", "service0010")
        tree = _make_tree(REAL_DEVICE, MAC, [
            (decoy_p, UUID_DECOY), (target_p, UUID)])
        target_obj, target_calls = _write_object()
        decoy_obj, decoy_calls = _write_object()
        iface, _ = self._make_iface(tree, bus_objects={
            target_p: target_obj, decoy_p: decoy_obj})

        self.assertIs(iface.gatt_write(MAC, UUID, "0x01"), True)
        self.assertEqual(target_calls, [[0x01]])
        self.assertEqual(decoy_calls, [])

    def test_same_uuid_on_two_devices_selects_requested_mac(self):
        """Both devices expose the SAME UUID: MAC -> Device1.Address ->
        characteristic-under-THAT-device must pick the requested
        device's characteristic, never the first UUID match."""
        other_char_p = _char_path(OTHER_DEVICE)
        own_char_p = _char_path(REAL_DEVICE)
        tree = {ADAPTER: {"org.bluez.Adapter1": {"Address": "0A:0B:0C:0D:0E:01"}}}
        tree.update(_make_tree(REAL_DEVICE, MAC, [(own_char_p, UUID)]))
        # Overlay the other device + its same-UUID characteristic (added
        # FIRST in iteration order to prove selection is not accidental).
        other_tree = _make_tree(OTHER_DEVICE, OTHER_MAC, [(other_char_p, UUID)])
        ordered = {k: v for k, v in other_tree.items() if k != ADAPTER}
        ordered.update({k: v for k, v in tree.items() if k != ADAPTER})
        ordered[ADAPTER] = tree[ADAPTER]

        own_obj, own_calls = _write_object()
        other_obj, other_calls = _write_object()
        iface, _ = self._make_iface(ordered, bus_objects={
            own_char_p: own_obj, other_char_p: other_obj})

        self.assertIs(iface.gatt_write(MAC, UUID, "0x7f"), True)
        self.assertEqual(own_calls, [[0x7F]])
        self.assertEqual(other_calls, [],
                         "the other device's same-UUID characteristic "
                         "must never be selected")

    def test_short_uuid_matches_bluetooth_base_expansion(self):
        """Config may carry the short 16-bit form ("fdf0"); BlueZ reports
        the full 128-bit form -- both must match."""
        char_p = _char_path(REAL_DEVICE)
        tree = _make_tree(REAL_DEVICE, MAC,
                          [(char_p, "0000fdf0-0000-1000-8000-00805f9b34fb")])
        char_obj, calls = _write_object()
        iface, _ = self._make_iface(tree, bus_objects={char_p: char_obj})

        self.assertIs(iface.gatt_write(MAC, "fdf0", "0xff"), True)
        self.assertEqual(calls, [[0xFF]])

    def test_ownership_chain_can_reject_path_nested_characteristic(self):
        """A path-nested characteristic whose parent GattService1
        declares a DIFFERENT Device must be rejected (the Service ->
        Device chain outranks the path shape)."""
        char_p = _char_path(REAL_DEVICE)
        tree = _make_tree(REAL_DEVICE, MAC, [(char_p, UUID)])
        # Corrupt the parent service's Device property.
        svc_p = char_p.rsplit("/char", 1)[0]
        tree[svc_p]["org.bluez.GattService1"]["Device"] = OTHER_DEVICE
        char_obj, calls = _write_object()
        iface, _ = self._make_iface(tree, bus_objects={char_p: char_obj})

        self.assertIs(iface.gatt_write(MAC, UUID, "0xff"), False)
        self.assertEqual(calls, [])
        self.assertIn("no characteristic", iface.logger.all_text())


class TestFallbackLifecycle(_GattFallbackTestBase):
    def test_cache_hit_skips_get_managed_objects(self):
        """A valid cached characteristic object writes directly -- no
        GetManagedObjects before every single GATT write."""
        char_p = _char_path(REAL_DEVICE)
        tree = _make_tree(REAL_DEVICE, MAC, [(char_p, UUID)])
        char_obj, calls = _write_object()
        iface, om = self._make_iface(tree, bus_objects={char_p: char_obj})

        self.assertIs(iface.gatt_write(MAC, UUID, "0xff"), True)
        self.assertIs(iface.gatt_write(MAC, UUID, "0xfe"), True)
        self.assertIs(iface.gatt_write(MAC, UUID, "0xfd"), True)
        self.assertEqual(calls, [[0xFF], [0xFE], [0xFD]])
        self.assertEqual(om.calls, 1,
                         "only the first write may resolve; cache hits "
                         "write straight to the known-good object")

    def test_stale_cached_characteristic_re_resolves_and_retries_once(self):
        """REQUIRED: write fails (object gone) -> cache invalidated ->
        MAC+UUID resolution -> NEW characteristic path -> exactly one
        retry -> success.  Never the stale path's state."""
        old_p = _char_path(REAL_DEVICE)
        tree1 = _make_tree(REAL_DEVICE, MAC, [(old_p, UUID)])
        old_obj, old_calls = _write_object()
        iface, om = self._make_iface(tree1, bus_objects={old_p: old_obj})

        self.assertIs(iface.gatt_write(MAC, UUID, "0xff"), True)
        self.assertEqual(iface._char_paths[(MAC.lower(), UUID.lower())], old_p)

        # Reconnect: BlueZ re-exported the device under a NEW suffix;
        # the whole old hierarchy (device, service, characteristic) is
        # GONE from the bus.
        new_p = _char_path(NEW_DEVICE)
        tree2 = _make_tree(NEW_DEVICE, MAC, [(new_p, UUID)])
        new_obj, new_calls = _write_object()
        iface.device_manager.tree = tree2
        iface.bus._objects = {new_p: new_obj}

        self.assertIs(iface.gatt_write(MAC, UUID, "0xfe"), True)
        # Stale path attempted exactly once (the failed cache write)...
        self.assertEqual(len(old_calls), 1)
        # ...re-resolved from the fresh tree, retried once, succeeded.
        self.assertEqual(new_calls, [[0xFE]])
        self.assertEqual(iface._char_paths[(MAC.lower(), UUID.lower())], new_p)
        self.assertEqual(om.calls, 2,
                         "second resolution must hit GetManagedObjects "
                         "(fresh BlueZ state after reconnect)")
        self.assertEqual(iface.resolve_characteristic_path(MAC, UUID), new_p)

    def test_reconnect_resolution_returns_current_path_not_stale(self):
        """First resolution -> dev_66_58_...; after reconnect the SAME
        (MAC, UUID) must resolve to dev_AA_BB_CC_DD_EE_FF -- never the
        stale first path."""
        old_p = _char_path(REAL_DEVICE)
        iface, om = self._make_iface(
            _make_tree(REAL_DEVICE, MAC, [(old_p, UUID)]))
        self.assertEqual(iface.resolve_characteristic_path(MAC, UUID), old_p)

        new_p = _char_path(NEW_DEVICE)
        iface.device_manager.tree = _make_tree(NEW_DEVICE, MAC, [(new_p, UUID)])
        second = iface.resolve_characteristic_path(MAC, UUID)
        self.assertEqual(second, new_p)
        self.assertNotEqual(second, old_p,
                            "the stale first path must not be returned")
        self.assertEqual(om.calls, 2)

    def test_retry_is_never_a_loop(self):
        """A characteristic that keeps failing with missing-object errors
        gets exactly TWO write attempts (cached + freshly resolved) and
        the real failure is propagated as False."""
        old_p = _char_path(REAL_DEVICE)
        tree1 = _make_tree(REAL_DEVICE, MAC, [(old_p, UUID)])
        old_obj, old_calls = _write_object()
        iface, _ = self._make_iface(tree1, bus_objects={old_p: old_obj})
        self.assertIs(iface.gatt_write(MAC, UUID, "0xff"), True)

        # Everything vanishes (device removed, not re-paired).
        iface.device_manager.tree = {
            ADAPTER: {"org.bluez.Adapter1": {"Address": "0A:0B:0C:0D:0E:01"}}}
        iface.bus._objects = {}

        self.assertIs(iface.gatt_write(MAC, UUID, "0xfe"), False)
        self.assertEqual(len(old_calls), 1,
                         "the stale cached object is attempted at most once")

    def test_non_stale_write_error_does_not_re_resolve(self):
        """org.bluez.Error.NotConnected on a LIVE object is a real
        failure, not a stale cache -- no resolution round-trip, no
        retry, False propagated."""
        char_p = _char_path(REAL_DEVICE)
        tree = _make_tree(REAL_DEVICE, MAC, [(char_p, UUID)])
        from _bluez_stub import _StubDBusException
        char_obj, calls = _write_object(results=[
            _StubDBusException(NOT_CONNECTED, "NotConnected"),
            _StubDBusException(NOT_CONNECTED, "NotConnected")])
        iface, om = self._make_iface(tree, bus_objects={char_p: char_obj})

        # First write populates the cache (resolution happens), then fails.
        self.assertIs(iface.gatt_write(MAC, UUID, "0xff"), False)
        self.assertEqual(om.calls, 1)
        # Second write: cache HIT -> real error -> stop.  No re-resolution.
        self.assertIs(iface.gatt_write(MAC, UUID, "0xff"), False)
        self.assertEqual(om.calls, 1,
                         "a live-object error must not trigger GetManagedObjects")
        self.assertEqual(len(calls), 2,
                         "one failed write per gatt_write call, no retries")

    def test_no_matching_device_returns_false_without_probing(self):
        """MAC absent from GetManagedObjects: no guessed path is probed,
        no WriteValue attempted, useful diagnostic preserved."""
        char_p = _char_path(REAL_DEVICE)
        tree = _make_tree(REAL_DEVICE, OTHER_MAC, [(char_p, UUID)])
        char_obj, calls = _write_object()
        iface, _ = self._make_iface(tree, bus_objects={char_p: char_obj})

        self.assertIs(iface.gatt_write(MAC, UUID, "0xff"), False)
        self.assertEqual(calls, [])
        self.assertIn(
            "no org.bluez.Device1 with Address %s" % MAC,
            iface.logger.debug_text())

    def test_no_matching_characteristic_returns_false(self):
        """Device exists but the UUID does not -- and a same-UUID
        characteristic on ANOTHER device must not be selected."""
        own_p = _char_path(REAL_DEVICE, "0011", "service0010")
        tree = _make_tree(REAL_DEVICE, MAC, [(own_p, UUID_DECOY)])
        # Another device carries the requested UUID.
        other_p = _char_path(OTHER_DEVICE)
        tree.update({k: v for k, v in
                     _make_tree(OTHER_DEVICE, OTHER_MAC,
                                [(other_p, UUID)]).items() if k != ADAPTER})
        own_obj, own_calls = _write_object()
        other_obj, other_calls = _write_object()
        iface, _ = self._make_iface(tree, bus_objects={
            own_p: own_obj, other_p: other_obj})

        self.assertIs(iface.gatt_write(MAC, UUID, "0xff"), False)
        self.assertEqual(own_calls, [])
        self.assertEqual(other_calls, [],
                         "another device's characteristic must never be used")
        self.assertIn("no org.bluez.GattCharacteristic1 with UUID %s" % UUID,
                      iface.logger.debug_text())

    def test_get_managed_objects_failure_returns_false(self):
        char_p = _char_path(REAL_DEVICE)
        tree = _make_tree(REAL_DEVICE, MAC, [(char_p, UUID)])
        char_obj, calls = _write_object()
        iface, _ = self._make_iface(tree, bus_objects={char_p: char_obj})
        iface.device_manager = None  # D-Bus dead: cannot even enumerate

        self.assertIs(iface.gatt_write(MAC, UUID, "0xff"), False)
        self.assertEqual(calls, [])

    def test_invalid_value_rejected_before_any_dbus_traffic(self):
        char_p = _char_path(REAL_DEVICE)
        tree = _make_tree(REAL_DEVICE, MAC, [(char_p, UUID)])
        char_obj, calls = _write_object()
        iface, om = self._make_iface(tree, bus_objects={char_p: char_obj})

        for bad in ("zz", "0x", "", None, True, 256, [1, "x"]):
            self.assertIs(iface.gatt_write(MAC, UUID, bad), False)
        self.assertEqual(calls, [])
        self.assertEqual(om.calls, 0,
                         "value validation must precede any D-Bus traffic")

    def test_value_forms_and_case_insensitive_cache_key(self):
        """Hex strings ("0xff"/"ff01"), ints, bytes and int-lists map to
        byte payloads; the cache key normalizes MAC/UUID case."""
        char_p = _char_path(REAL_DEVICE)
        tree = _make_tree(REAL_DEVICE, MAC, [(char_p, UUID.upper())])
        char_obj, calls = _write_object()
        iface, om = self._make_iface(tree, bus_objects={char_p: char_obj})

        self.assertIs(iface.gatt_write(MAC.lower(), UUID, "0xff"), True)
        self.assertIs(iface.gatt_write(MAC, UUID, "ff01"), True)
        self.assertIs(iface.gatt_write(MAC, UUID, 0x02), True)
        self.assertIs(iface.gatt_write(MAC, UUID, b"\x03"), True)
        self.assertEqual(calls, [[0xFF], [0xFF, 0x01], [0x02], [0x03]])
        self.assertEqual(om.calls, 1,
                         "case-normalized identity must hit the same cache")


class TestBackendFallbackChain(unittest.TestCase):
    """DBusBackend.write_characteristic wiring: the bluetoothctl pool
    stays the primary path (existing behavior preserved); the D-Bus
    GATT fallback runs when the pool is absent, fails, or raises."""

    @classmethod
    def setUpClass(cls):
        cls._stub_names = _install_dbus_stub()
        import asha_manager.bluetooth.backend.dbus as mod
        cls._mod = importlib.reload(mod)
        cls._backend_cls = mod.DBusBackend

    @classmethod
    def tearDownClass(cls):
        for name in cls._stub_names:
            sys.modules.pop(name, None)
        importlib.reload(cls._mod)

    class _FakePool:
        def __init__(self, result=True, exc=None):
            self.result = result
            self.exc = exc
            self.calls = []

        def execute(self, mac, uuid, value, timeout=None):
            self.calls.append((mac, uuid, value, timeout))
            if self.exc is not None:
                raise self.exc
            return self.result

    class _FakeProxy:
        def __init__(self, result=True, exc=None):
            self.result = result
            self.exc = exc
            self.calls = []

        def gatt_write(self, mac, uuid, value, timeout=None):
            self.calls.append((mac, uuid, value, timeout))
            if self.exc is not None:
                raise self.exc
            return self.result

    def _backend(self, pool=None, proxy=None):
        b = self._backend_cls.__new__(self._backend_cls)
        b._pool = pool
        b._proxy = proxy
        b.logger = _Logger()
        return b

    def test_pool_success_short_circuits(self):
        pool = self._FakePool(result=True)
        proxy = self._FakeProxy()
        b = self._backend(pool=pool, proxy=proxy)
        self.assertIs(b.write_characteristic(MAC, UUID, "0xff"), True)
        self.assertEqual(len(pool.calls), 1)
        self.assertEqual(proxy.calls, [],
                         "a successful pool write must not touch D-Bus")

    def test_no_pool_uses_dbus_fallback(self):
        proxy = self._FakeProxy(result=True)
        b = self._backend(pool=None, proxy=proxy)
        self.assertIs(b.write_characteristic(MAC, UUID, "0xff"), True)
        self.assertEqual(proxy.calls, [(MAC, UUID, "0xff", None)])

    def test_pool_failure_falls_back_to_dbus(self):
        pool = self._FakePool(result=False)
        proxy = self._FakeProxy(result=True)
        b = self._backend(pool=pool, proxy=proxy)
        self.assertIs(b.write_characteristic(MAC, UUID, "0xff", 3.0), True)
        self.assertEqual(pool.calls, [(MAC, UUID, "0xff", 3.0)])
        self.assertEqual(proxy.calls, [(MAC, UUID, "0xff", 3.0)],
                         "the pool timeout is passed through to the fallback")

    def test_pool_exception_falls_back_to_dbus(self):
        pool = self._FakePool(exc=RuntimeError("pool wedged"))
        proxy = self._FakeProxy(result=True)
        b = self._backend(pool=pool, proxy=proxy)
        self.assertIs(b.write_characteristic(MAC, UUID, "0xff"), True)

    def test_dbus_fallback_failure_propagates_false(self):
        pool = self._FakePool(result=False)
        proxy = self._FakeProxy(result=False)
        b = self._backend(pool=pool, proxy=proxy)
        self.assertIs(b.write_characteristic(MAC, UUID, "0xff"), False)

    def test_dbus_fallback_exception_propagates_false(self):
        pool = self._FakePool(result=False)
        proxy = self._FakeProxy(exc=TimeoutError("D-Bus call timed out"))
        b = self._backend(pool=pool, proxy=proxy)
        self.assertIs(b.write_characteristic(MAC, UUID, "0xff"), False)
        self.assertIn("D-Bus GATT fallback write failed", b.logger.all_text())

    def test_open_breaker_in_cooldown_does_not_wedge_the_control_write(self):
        """Breaker isolation, effect direction (field work order 2026-10-16):
        with the REAL pool breaker open inside its cooldown, the backend's
        one logical write still completes through the D-Bus fallback.  The
        gate returns False before validation/accounting (pool.py:178-186),
        so no trial transaction runs and the breaker state is preserved --
        containment without suppression."""
        from test_bluetoothctl_pool_policy import make as make_pool
        real_pool = make_pool({"CIRCUIT_THRESHOLD": 5,
                               "CIRCUIT_COOLDOWN": 999.0})[2]
        real_pool._circuit_open = True
        real_pool._circuit_open_since = time.monotonic()
        proxy = self._FakeProxy(result=True)
        b = self._backend(pool=real_pool, proxy=proxy)
        with patch.object(real_pool, "_execute_echo") as trial:
            self.assertIs(b.write_characteristic(MAC, UUID, "0xff", 3.0), True)
        trial.assert_not_called()          # no trial while the cooldown holds
        self.assertEqual(proxy.calls, [(MAC, UUID, "0xff", 3.0)])
        self.assertTrue(real_pool._circuit_open)
        self.assertEqual(real_pool._consecutive_failures, 0)


class TestFallbackBoundaryAuthorization(_GattFallbackTestBase):
    """The composite backend's fallback-boundary authorization contract
    (supports_write_authorization): a primary attempt can block for a long
    time while the authorizing operation is invalidated (ASHA-CONTROL
    lifecycle race, production log 2026-10-22 00:50); the fallback
    revalidation must refuse such an operation so the stale command never
    lands through the other transport."""

    @classmethod
    def setUpClass(cls):
        super().setUpClass()
        assert cls._backend_cls.supports_write_authorization is True

    class _FakePool:
        def __init__(self, result=True, exc=None):
            self.result = result
            self.exc = exc
            self.calls = []

        def execute(self, mac, uuid, value, timeout=None):
            self.calls.append((mac, uuid, value, timeout))
            if self.exc is not None:
                raise self.exc
            return self.result

    class _FakeProxy:
        def __init__(self, result=True, exc=None):
            self.result = result
            self.exc = exc
            self.calls = []

        def gatt_write(self, mac, uuid, value, timeout=None):
            self.calls.append((mac, uuid, value, timeout))
            if self.exc is not None:
                raise self.exc
            return self.result

    def _backend(self, pool=None, proxy=None):
        b = self._backend_cls.__new__(self._backend_cls)
        b._pool = pool
        b._proxy = proxy
        b.logger = _Logger()
        return b

    def _authorized(self, value):
        return (lambda: value)

    def test_pool_failure_with_declined_authorization_skips_fallback(self):
        pool = self._FakePool(result=False)
        proxy = self._FakeProxy(result=True)
        b = self._backend(pool=pool, proxy=proxy)
        self.assertIs(b.write_characteristic(MAC, UUID, "0xff", 3.0,
                                             authorize=self._authorized(False)),
                      False)
        self.assertEqual(len(pool.calls), 1)
        self.assertEqual(proxy.calls, [],
                         "a declined authorization must never reach the fallback")
        self.assertTrue(b.logger.all_text().find("not authorized") >= 0)

    def test_pool_exception_with_declined_authorization_skips_fallback(self):
        pool = self._FakePool(exc=RuntimeError("pool wedged"))
        proxy = self._FakeProxy(result=True)
        b = self._backend(pool=pool, proxy=proxy)
        self.assertIs(b.write_characteristic(MAC, UUID, "0xff",
                                             authorize=self._authorized(False)),
                      False)
        self.assertEqual(proxy.calls, [])
        self.assertTrue(b.logger.all_text().find("not authorized") >= 0)

    def test_granted_authorization_still_falls_back(self):
        pool = self._FakePool(result=False)
        proxy = self._FakeProxy(result=True)
        b = self._backend(pool=pool, proxy=proxy)
        self.assertIs(b.write_characteristic(MAC, UUID, "0xff",
                                             authorize=self._authorized(True)),
                      True)
        self.assertEqual(len(proxy.calls), 1,
                         "an authorized operation keeps the fallback behavior")

    def test_no_pool_declined_authorization_skips_the_write(self):
        proxy = self._FakeProxy(result=True)
        b = self._backend(pool=None, proxy=proxy)
        self.assertIs(b.write_characteristic(MAC, UUID, "0xff",
                                             authorize=self._authorized(False)),
                      False)
        self.assertEqual(proxy.calls, [])

    def test_pool_success_never_consults_authorization(self):
        pool = self._FakePool(result=True)
        consulted = []

        def authorize():
            consulted.append(True)
            return False

        proxy = self._FakeProxy()
        b = self._backend(pool=pool, proxy=proxy)
        self.assertIs(b.write_characteristic(MAC, UUID, "0xff", authorize=authorize),
                      True)
        self.assertEqual(consulted, [],
                         "a successful primary write short-circuits before the "
                         "authorization boundary")
        self.assertEqual(proxy.calls, [])


if __name__ == "__main__":
    unittest.main()

class TestGtkReconnectBinding(_GattFallbackTestBase):
    """GTK refreshes handles within an observed BlueZ device, never by name."""
    @classmethod
    def setUpClass(cls):
        cls._prior_modules = dict(sys.modules)
        super().setUpClass()

    @classmethod
    def tearDownClass(cls):
        for name in cls._stub_names:
            if name in cls._prior_modules:
                sys.modules[name] = cls._prior_modules[name]
            else:
                sys.modules.pop(name, None)
        importlib.reload(cls._mod)

    def rotated(self):
        old = '0A:0B:0C:0D:0E:13'
        # Intentionally unrelated suffix: guessing dev_<old MAC> cannot pass.
        device = '/org/bluez/hci0/dev_observed_binding'
        char = _char_path(device, '003e', 'service0036')
        obj, writes = _write_object()
        iface, om = self._make_iface(_make_tree(device, old, [(char, UUID)]), {char: obj})
        self.assertEqual(iface.resolve_device_path(old), device)
        om.tree[device][DEVICE1]['Address'] = MAC
        return iface, om, old, device, char, writes

    def test_rotated_address_manual_writes_observed_characteristic(self):
        iface, om, old, device, char, writes = self.rotated()
        before = om.calls
        self.assertTrue(iface.gatt_write_manual(old, UUID, '0xE0'))
        self.assertEqual(writes, [[0xE0]])
        self.assertEqual(om.calls, before + 1)
        # The automatic writers (ASHA-CONTROL Start/Stop, GATT triggers) follow the
        # same observed device binding after an address change.
        self.assertEqual(iface.resolve_characteristic_path(old, UUID), char)

    def test_manual_refreshes_changed_characteristic_even_when_old_still_answers(self):
        iface, om, old, device, char, writes = self.rotated()
        iface._char_paths[(old.lower(), UUID)] = char
        newchar = _char_path(device, '0050', 'service0040')
        newobj, newwrites = _write_object()
        iface.bus._objects[newchar] = newobj
        om.tree = _make_tree(device, MAC, [(newchar, UUID)])
        self.assertTrue(iface.gatt_write_manual(old, UUID, '0xE0'))
        self.assertEqual(writes, [])
        self.assertEqual(newwrites, [[0xE0]])

    def test_no_binding_does_not_guess_from_path_or_name(self):
        iface, om, old, device, char, writes = self.rotated()
        iface._device_paths.clear()
        om.tree[device][DEVICE1]['Name'] = "My Hearing Device"
        self.assertFalse(iface.gatt_write_manual(old, UUID, '0xE0'))
        self.assertEqual(writes, [])

    def test_disconnected_unresolved_or_removed_binding_never_writes(self):
        for state in ('disconnected', 'unresolved', 'removed'):
            with self.subTest(state=state):
                iface, om, old, device, char, writes = self.rotated()
                if state == 'removed': om.tree.pop(device)
                else: om.tree[device][DEVICE1]['Connected' if state == 'disconnected' else 'ServicesResolved'] = False
                self.assertFalse(iface.gatt_write_manual(old, UUID, '0xE0'))
                self.assertEqual(writes, [])
                self.assertNotIn(old.lower(), iface._device_paths)

    def test_removal_signal_invalidates_binding_before_path_reuse(self):
        iface, om, old, device, char, writes = self.rotated()
        iface._char_paths[(old.lower(), UUID)] = char
        iface._gatt_device_removed(device, [DEVICE1])
        self.assertNotIn(old.lower(), iface._device_paths)
        self.assertEqual(iface._char_paths, {})
        self.assertFalse(iface.gatt_write_manual(old, UUID, '0xE0'))
        self.assertEqual(writes, [])

    def test_same_uuid_under_other_device_is_not_selected(self):
        iface, om, old, device, char, writes = self.rotated()
        om.tree[char][GATT1]['UUID'] = UUID_DECOY
        otherchar = _char_path(OTHER_DEVICE)
        obj, otherwrites = _write_object()
        iface.bus._objects[otherchar] = obj
        om.tree.update(_make_tree(OTHER_DEVICE, OTHER_MAC, [(otherchar, UUID)]))
        self.assertFalse(iface.gatt_write_manual(old, UUID, '0xE0'))
        self.assertEqual(writes + otherwrites, [])

    def test_write_exception_propagates_without_retry(self):
        iface, om, old, device, char, writes = self.rotated()
        obj, attempts = _write_object([TimeoutError('uncertain response')])
        iface.bus._objects[char] = obj
        with self.assertRaises(TimeoutError):
            iface.gatt_write_manual(old, UUID, '0xE0')
        self.assertEqual(attempts, [[0xE0]])

    def test_current_address_at_new_device_path_wins_over_old_binding(self):
        iface, om, old, device, char, writes = self.rotated()
        newchar = _char_path(NEW_DEVICE)
        obj, newwrites = _write_object()
        iface.bus._objects[newchar] = obj
        om.tree.update(_make_tree(NEW_DEVICE, old, [(newchar, UUID)]))
        self.assertTrue(iface.gatt_write_manual(old, UUID, '0xE0'))
        self.assertEqual(writes, [])
        self.assertEqual(newwrites, [[0xE0]])

