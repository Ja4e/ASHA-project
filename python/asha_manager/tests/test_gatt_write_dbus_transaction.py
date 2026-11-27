
#!/usr/bin/env python3
"""D-Bus-transaction-level audit tests for the GATT volume write.

These tests pin the EXACT D-Bus transaction ``asha_manager`` generates for
the GATT write of characteristic

    UUID  00e4ca9e-ab14-41e4-8823-f9e70c7e91df
    value 0xFF

and prove it is wire-equivalent to ``bluetoothctl``'s
``gatt.select-attribute <uuid>`` + ``gatt.write 0xFF``:

    bus:         system bus
    destination: org.bluez
    path:        <the characteristic object path BlueZ itself exports>
    interface:   org.bluez.GattCharacteristic1
    member:      WriteValue
    signature:   (ay a{sv})
    value:       ay [0xFF]    (dbus.Array(payload, signature="y"))
    options:     a{sv} {}     (plain Python {} -- python-dbus encodes a
                               dict as a{sv}; empty options = default
                               write-with-response, exactly what
                               bluetoothctl sends for plain gatt.write)

Gap this file closes relative to test_dbus_gatt_fallback.py: the shared
stub's ``dbus.Array`` DISCARDS the signature, so no earlier test asserted
the "ay" encoding, the empty a{sv} options dict, the full
(destination, path, interface, member, arg-encodings) transaction, the
DbusProxy async-wrapper argument forwarding, or that VOLUME_ID ==
VOLUME_SEC_ID cannot produce a duplicate write per device.

The REAL BluezDBusInterface / DbusProxy classes execute against the
shared python-dbus stub (tests/_bluez_stub.py) with the ``dbus.Array``
factory replaced by a RECORDING one that keeps the signature.  The stub
is removed afterwards so the rest of the suite still sees the production
"D-Bus not available" state.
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
    _Logger,
    _MissingObject,
    _install_dbus_stub,
)

# ----------------------------------------------------------------------
# The user-reported live topology (from the bluetoothctl reproduction):
# device 0A:0B:0C:0D:0E:41 is exported at /org/bluez/hci0/dev_0A_0B_0C_0D_0E_41
# and the volume characteristic lives at service0036/char003e.
# ----------------------------------------------------------------------
MAC = "0A:0B:0C:0D:0E:41"
DEVICE_PATH = "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_41"
CHAR_PATH = "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_41/service0036/char003e"
UUID = "00e4ca9e-ab14-41e4-8823-f9e70c7e91df"
ADAPTER = "/org/bluez/hci0"

# A second topology that proves address != path suffix (the pinned
# real-hardware regression: 0A:0B:0C:0D:0E:10 at dev_0A_0B_0C_0D_0E_98).
MAC2 = "0A:0B:0C:0D:0E:10"
DEVICE_PATH2 = "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_98"
CHAR_PATH2 = DEVICE_PATH2 + "/service0010/char0011"

GATT1 = "org.bluez.GattCharacteristic1"
DEVICE1 = "org.bluez.Device1"

# What `bluetoothctl gatt.select-attribute <uuid>` + `gatt.write 0xFF`
# put on the system bus (BlueZ gatt-client -> GattCharacteristic1.
# WriteValue with an EMPTY options dict = default write WITH response):
BLUETOOTHCTL_TRANSACTION = {
    "bus": "system",
    "destination": "org.bluez",
    "interface": "org.bluez.GattCharacteristic1",
    "member": "WriteValue",
    "signature": "(aya{sv})",
    "value_encoding": "ay",
    "value_bytes": [0xFF],
    "options_encoding": "a{sv}",
    "options": {},
}


# ----------------------------------------------------------------------
# Recording fakes
# ----------------------------------------------------------------------
class _TaggedArray(list):
    """Stands in for the production dbus.Array result: keeps BOTH the
    payload and the signature the production code requested."""

    def __init__(self, seq, signature):
        super().__init__(seq)
        self.signature = signature


class _RecordingBus:
    """Fake system bus: records EVERY get_object probe (bus_name, path)
    so a write aimed at a constructed/wrong path becomes visible."""

    def __init__(self, objects):
        self._objects = dict(objects)
        self._missing = {}
        self.probes = []

    def get_object(self, bus_name, path):
        self.probes.append((bus_name, path))
        if path in self._objects:
            return self._objects[path]
        if path not in self._missing:
            self._missing[path] = _MissingObject(path)
        return self._missing[path]


def _make_char_obj(results=None):
    """GattCharacteristic1 export.  ``ifcalls`` records (iface, method,
    (payload, options)) as the production code dispatches; ``calls``
    records per-call (payload, options).  `results`: per-call outcomes
    (None = success)."""
    calls = []

    def _handler(payload, options):
        calls.append((payload, options))
        if results:
            outcome = results.pop(0)
            if isinstance(outcome, Exception):
                raise outcome

    return _DeviceObject({(GATT1, "WriteValue"): _handler}, []), calls


def _make_tree(device_path, address, char_path, uuid):
    tree = {ADAPTER: {"org.bluez.Adapter1": {"Address": "0A:0B:0C:0D:0E:01"}}}
    tree[device_path] = {DEVICE1: {
        "Address": address,
        "Connected": True,
        "ServicesResolved": True,
        "UUIDs": [uuid],
    }}
    svc_path = char_path.rsplit("/char", 1)[0]
    tree[svc_path] = {"org.bluez.GattService1": {
        "UUID": uuid, "Device": device_path}}
    tree[char_path] = {GATT1: {"UUID": uuid, "Service": svc_path}}
    return tree


class _FakeObjectManager:
    def __init__(self):
        self.tree = {}
        self.calls = 0

    def GetManagedObjects(self):
        self.calls += 1
        return self.tree


class _TxnBase(unittest.TestCase):
    """Installs the dbus stub WITH a recording dbus.Array for the whole
    class; the real production classes execute against it."""

    @classmethod
    def setUpClass(cls):
        cls._stub_names = _install_dbus_stub()
        import dbus as _dbus_mod
        cls._original_array = _dbus_mod.Array
        cls._built_arrays = []

        def _recording_array(seq, signature=None):
            arr = _TaggedArray(seq, signature)
            cls._built_arrays.append(arr)
            return arr

        _dbus_mod.Array = _recording_array

        import asha_manager.bluetooth.backend.dbus as mod
        cls._mod = importlib.reload(mod)
        cls._iface_cls = mod.BluezDBusInterface
        cls._proxy_cls = mod.DbusProxy
        cls._backend_cls = mod.DBusBackend

    @classmethod
    def tearDownClass(cls):
        import dbus as _dbus_mod
        _dbus_mod.Array = cls._original_array
        for name in cls._stub_names:
            sys.modules.pop(name, None)
        importlib.reload(cls._mod)  # restore production HAS_DBUS=False

    def _make_iface(self, tree, bus_objects=None):
        self._built_arrays.clear()
        om = _FakeObjectManager()
        om.tree = tree
        bus = _RecordingBus(bus_objects or {})
        iface = self._iface_cls.__new__(self._iface_cls)
        iface.config = None
        iface.logger = _Logger()
        iface.bus = bus
        iface.device_manager = om
        iface._scanning = False
        iface._device_paths = {}
        iface._device_paths_lock = threading.Lock()
        iface._path_miss_log = {}
        iface._char_paths = {}
        iface._char_paths_lock = threading.Lock()
        iface.adapter = object()
        return iface, bus, om

    @staticmethod
    def _last_write(char_obj):
        """The (iface, method, payload, options) of the last WriteValue
        the production code dispatched."""
        assert char_obj._calls, "no WriteValue was dispatched"
        iface, method, args = char_obj._calls[-1]
        return iface, method, args[0], args[1]

    def _assert_write_encoding(self, char_obj, value_bytes=(0xFF,)):
        """Shared assertion: GattCharacteristic1.WriteValue with an
        ay[value] payload and an empty a{sv}-encodable options dict."""
        iface, method, payload, options = self._last_write(char_obj)
        assert iface == GATT1, iface
        assert method == "WriteValue", method
        assert isinstance(payload, _TaggedArray), type(payload)
        assert payload.signature == "y", payload.signature
        assert [int(b) for b in payload] == list(value_bytes), list(payload)
        assert isinstance(options, dict), type(options)
        assert options == {}, options
        return payload, options


# ----------------------------------------------------------------------
# A. The exact D-Bus transaction
# ----------------------------------------------------------------------
class TestWriteValueTransaction(_TxnBase):
    """Full (destination, path, interface, member, encodings)
    equivalence with bluetoothctl's `gatt.write 0xFF`."""

    def test_exact_transaction_on_reported_device(self):
        """The reported live topology: MAC 0A:0B:0C:0D:0E:41 at
        dev_0A_0B_0C_0D_0E_41, characteristic service0036/char003e.
        gatt_write(MAC, UUID, "0xff") must produce EXACTLY the
        bluetoothctl-equivalent transaction."""
        char_obj, calls = _make_char_obj()
        iface, bus, om = self._make_iface(
            _make_tree(DEVICE_PATH, MAC, CHAR_PATH, UUID),
            bus_objects={CHAR_PATH: char_obj})

        self.assertIs(iface.gatt_write(MAC, UUID, "0xff"), True)

        # 1) ONE bus probe, on the REAL characteristic object -- nothing
        #    else was probed (no constructed path, no other device).
        self.assertEqual(bus.probes, [("org.bluez", CHAR_PATH)])
        # 2) Interface + member the production code used.
        # 3) Payload: dbus.Array built with signature "y", exactly ONE
        #    byte, value 0xFF.
        # 4) Options: empty plain dict (python-dbus encodes a dict as
        #    a{sv}) -> default write-with-response, no Write-Command.
        self._assert_write_encoding(char_obj)
        # 5) The assembled transaction equals the bluetoothctl one.
        iface_name, method, payload, options = self._last_write(char_obj)
        self.assertNotIn("Write-Command", options,
                         "plain gatt.write sends NO Write-Command option "
                         "(default write-with-response)")
        asha_txn = {
            "destination": bus.probes[0][0],
            "path": bus.probes[0][1],
            "interface": iface_name,
            "member": method,
            "signature": "(ay" + "a{sv})",
            "value_encoding": "ay",
            "value_bytes": [int(b) for b in payload],
            "options_encoding": "a{sv}",
            "options": dict(options),
        }
        self.assertEqual(
            (asha_txn["destination"], asha_txn["path"],
             asha_txn["interface"], asha_txn["member"],
             asha_txn["signature"], asha_txn["value_encoding"],
             asha_txn["value_bytes"], asha_txn["options_encoding"],
             asha_txn["options"]),
            (BLUETOOTHCTL_TRANSACTION["destination"], CHAR_PATH,
             BLUETOOTHCTL_TRANSACTION["interface"],
             BLUETOOTHCTL_TRANSACTION["member"],
             BLUETOOTHCTL_TRANSACTION["signature"],
             BLUETOOTHCTL_TRANSACTION["value_encoding"],
             BLUETOOTHCTL_TRANSACTION["value_bytes"],
             BLUETOOTHCTL_TRANSACTION["options_encoding"],
             BLUETOOTHCTL_TRANSACTION["options"]))
        self.assertEqual(len(calls), 1)
        # The ONLY dbus.Array built was the payload with signature "y".
        self.assertEqual(len(self._built_arrays), 1)
        self.assertIs(self._built_arrays[0], payload)
        self.assertEqual(self._built_arrays[0].signature, "y")

    def test_payload_is_not_the_ascii_string_0xff(self):
        """"0xff" must become the single byte 0xFF -- never the 4-byte
        ASCII encoding b"0xff" (0x30 0x78 0x66 0x66)."""
        char_obj, _ = _make_char_obj()
        iface, _, _ = self._make_iface(
            _make_tree(DEVICE_PATH, MAC, CHAR_PATH, UUID),
            bus_objects={CHAR_PATH: char_obj})

        self.assertIs(iface.gatt_write(MAC, UUID, "0xff"), True)
        _i, _m, payload, _o = self._last_write(char_obj)
        self.assertNotEqual([int(b) for b in payload], list(b"0xff"),
                            "ascii '0xff' on the wire")
        self.assertEqual([int(b) for b in payload], [0xFF])

    def test_path_is_never_constructed_from_the_address(self):
        """Address 0A:0B:0C:0D:0E:10 lives at dev_0A_0B_0C_0D_0E_98
        (pinned regression).  The write must go to the path BlueZ
        reports; a dev_0A_0B_0C_0D_0E_10 construction must NEVER be
        probed."""
        char_obj, _ = _make_char_obj()
        iface, bus, _ = self._make_iface(
            _make_tree(DEVICE_PATH2, MAC2, CHAR_PATH2, UUID),
            bus_objects={CHAR_PATH2: char_obj})

        self.assertIs(iface.gatt_write(MAC2, UUID, "0xff"), True)
        for bus_name, path in bus.probes:
            self.assertNotIn("dev_0A_0B_0C_0D_0E_10", path,
                             "a path constructed from the address was probed")
        self.assertEqual(bus.probes, [("org.bluez", CHAR_PATH2)])

    def test_same_uuid_on_another_device_is_never_targeted(self):
        """A decoy device exporting the SAME UUID (first in tree order)
        must not receive the write and must not even be probed."""
        decoy_mac = "11:22:33:44:55:66"
        decoy_dev = "/org/bluez/hci0/dev_11_22_33_44_55_66"
        decoy_char = decoy_dev + "/service0036/char003e"
        target = _make_tree(DEVICE_PATH, MAC, CHAR_PATH, UUID)
        decoy = _make_tree(decoy_dev, decoy_mac, decoy_char, UUID)
        ordered = {}
        for k, v in decoy.items():
            if k != ADAPTER:
                ordered[k] = v
        for k, v in target.items():
            if k != ADAPTER:
                ordered[k] = v
        ordered[ADAPTER] = target[ADAPTER]

        target_obj, target_calls = _make_char_obj()
        decoy_obj, decoy_calls = _make_char_obj()
        iface, bus, _ = self._make_iface(ordered, bus_objects={
            CHAR_PATH: target_obj, decoy_char: decoy_obj})

        self.assertIs(iface.gatt_write(MAC, UUID, "0xff"), True)
        self.assertEqual([int(b) for b in target_calls[0][0]], [0xFF])
        self.assertEqual(decoy_calls, [],
                         "the decoy device's same-UUID characteristic "
                         "was written")
        for _bus_name, path in bus.probes:
            self.assertEqual(path, CHAR_PATH,
                             "only the requested device's characteristic "
                             "may be probed")

    def test_second_write_cache_hit_same_transaction_no_gmo(self):
        """A cache hit must re-issue the IDENTICAL transaction to the
        same path, without another GetManagedObjects round-trip."""
        char_obj, calls = _make_char_obj()
        iface, bus, om = self._make_iface(
            _make_tree(DEVICE_PATH, MAC, CHAR_PATH, UUID),
            bus_objects={CHAR_PATH: char_obj})

        self.assertIs(iface.gatt_write(MAC, UUID, "0xff"), True)
        self.assertIs(iface.gatt_write(MAC, UUID, "0xff"), True)
        self.assertEqual(om.calls, 1,
                         "cache hit must not re-enumerate the object tree")
        self.assertEqual(bus.probes, [("org.bluez", CHAR_PATH)] * 2,
                         "both writes hit the same characteristic object")
        self.assertEqual(len(char_obj._calls), 2)
        for ifc, m, a in char_obj._calls:
            self.assertEqual(ifc, GATT1)
            self.assertEqual(m, "WriteValue")
            payload, options = a
            self.assertEqual(payload.signature, "y")
            self.assertEqual([int(b) for b in payload], [0xFF])
            self.assertEqual(options, {})

    def test_stale_re_resolution_retry_keeps_same_encoding(self):
        """After a reconnect moved the hierarchy, the retried write on
        the FRESHLY resolved path must carry the identical
        (ay [0xFF], {}) encodings."""
        new_device = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF"
        new_char = new_device + "/service0036/char003e"
        old_obj, old_calls = _make_char_obj()
        iface, bus, om = self._make_iface(
            _make_tree(DEVICE_PATH, MAC, CHAR_PATH, UUID),
            bus_objects={CHAR_PATH: old_obj})
        self.assertIs(iface.gatt_write(MAC, UUID, "0xff"), True)

        # Reconnect: whole hierarchy re-exported under a new suffix.
        iface.device_manager.tree = _make_tree(new_device, MAC, new_char, UUID)
        new_obj, new_calls = _make_char_obj()
        bus._objects = {new_char: new_obj}

        self.assertIs(iface.gatt_write(MAC, UUID, "0xff"), True)
        self.assertEqual(len(old_calls), 1, "stale path attempted once")
        self.assertEqual(len(new_calls), 1, "exactly one retry")
        self._assert_write_encoding(new_obj)
        self.assertEqual(om.calls, 2)

    def test_case_insensitive_identity_same_transaction(self):
        """Upper-case MAC/UUID and '0xFF' must produce the same
        single-byte transaction (identity comparison and hex parsing are
        case-insensitive)."""
        char_obj, _ = _make_char_obj()
        iface, bus, _ = self._make_iface(
            _make_tree(DEVICE_PATH, MAC, CHAR_PATH, UUID),
            bus_objects={CHAR_PATH: char_obj})

        self.assertIs(iface.gatt_write(MAC.upper(), UUID.upper(), "0xFF"), True)
        self.assertEqual(bus.probes, [("org.bluez", CHAR_PATH)])
        self._assert_write_encoding(char_obj)


# ----------------------------------------------------------------------
# B. Config value conversion ("0xff" -> one byte 0xFF)
# ----------------------------------------------------------------------
class TestGattValueConversion(_TxnBase):
    def test_0xff_becomes_single_byte_ff(self):
        conv = self._iface_cls._gatt_value_to_bytes
        for form in ("0xff", "0xFF", "ff", " 0xff "):
            self.assertEqual(conv(form), bytearray([0xFF]), form)
        self.assertEqual(conv(0xFF), bytearray([0xFF]))
        self.assertEqual(conv(b"\xff"), bytearray([0xFF]))
        self.assertEqual(conv([0xFF]), bytearray([0xFF]))

    def test_multi_byte_hex(self):
        conv = self._iface_cls._gatt_value_to_bytes
        self.assertEqual(conv("0x0102"), bytearray([0x01, 0x02]))
        self.assertEqual(conv("0102"), bytearray([0x01, 0x02]))

    def test_rejects_ascii_odd_and_out_of_range(self):
        conv = self._iface_cls._gatt_value_to_bytes
        for bad in ("", "0x", "zz", "0x1", "0xGG", None, True, False,
                    256, -1, [1, "x"], [0x100]):
            with self.assertRaises((ValueError, TypeError),
                                    msg="should reject %r" % (bad,)):
                conv(bad)

    def test_full_write_uses_converted_single_byte(self):
        """End-to-end: config string '0xff' reaches the bus as ay [0xFF]."""
        char_obj, _ = _make_char_obj()
        iface, _, _ = self._make_iface(
            _make_tree(DEVICE_PATH, MAC, CHAR_PATH, UUID),
            bus_objects={CHAR_PATH: char_obj})

        self.assertIs(iface.gatt_write(MAC, UUID, "0xff"), True)
        self._assert_write_encoding(char_obj)


# ----------------------------------------------------------------------
# C. The DbusProxy async wrapper must not mutate the transaction
# ----------------------------------------------------------------------
class _FakeConfig:
    def get(self, key, type_hint, default, cli_key=None, env_key=None):
        if env_key is not None:
            import os
            if env_key in os.environ:
                return os.environ[env_key]
        return default


class _FakeReal:
    """Stands in for BluezDBusInterface INSIDE the proxy worker."""

    def __init__(self, delay=0.0):
        self.calls = []
        self.delay = delay

    def gatt_write(self, mac, uuid, value):
        if self.delay:
            time.sleep(self.delay)
        self.calls.append({"mac": mac, "uuid": uuid, "value": value})
        return True


class TestDbusProxyWrapper(_TxnBase):
    """Item 4 of the audit: trace THROUGH the async wrapper.  The worker
    thread executes `getattr(self._real, method)(*args, **kwargs)`, so
    any mutation of value/args by the proxy would surface here."""

    def _make_proxy(self, real):
        proxy = self._proxy_cls(_FakeConfig(), _Logger())
        # The stubbed BluezDBusInterface cannot initialize (no real
        # SystemBus); wait for that, then inject the fake as _real so the
        # worker's dispatch loop uses it.
        deadline = time.monotonic() + 5.0
        while not proxy._init_failed.is_set() and not proxy._healthy.is_set():
            if time.monotonic() > deadline:
                self.fail("proxy worker did not reach an init state")
            time.sleep(0.01)
        self.assertTrue(proxy._init_failed.is_set())
        proxy._real = real
        proxy._init_failed.clear()
        self._proxy = proxy
        return proxy

    def tearDown(self):
        try:
            self._proxy.stop()
        except Exception:
            pass
        super().tearDown()

    def test_wrapper_forwards_mac_uuid_value_unchanged(self):
        real = _FakeReal()
        proxy = self._make_proxy(real)
        result = proxy.gatt_write(MAC, UUID, "0xff", timeout=5.0)
        self.assertIs(result, True)
        self.assertEqual(
            real.calls, [{"mac": MAC, "uuid": UUID, "value": "0xff"}],
            "the proxy must forward (mac, uuid, value) verbatim -- no "
            "byte re-encoding, no path/interface/destination involvement")

    def test_wrapper_timeout_not_forwarded_as_kwarg(self):
        """The interface method's signature is gatt_write(mac, uuid,
        value): a forwarded timeout= kwarg would TypeError in the worker
        and silently kill the fallback.  The proxy consumes `timeout` as
        its own queue-wait bound instead."""
        real = _FakeReal()
        proxy = self._make_proxy(real)
        # The fake already mirrors the production signature exactly
        # (no timeout parameter) -- a forwarded kwarg would raise.
        self.assertIs(proxy.gatt_write(MAC, UUID, "0xff", timeout=5.0), True)
        self.assertEqual(len(real.calls), 1,
                         "timeout must be consumed by the proxy, not "
                         "forwarded to BluezDBusInterface.gatt_write")

    def test_wrapper_timeout_bounds_the_call(self):
        real = _FakeReal(delay=0.6)
        proxy = self._make_proxy(real)
        with self.assertRaises(TimeoutError):
            proxy.gatt_write(MAC, UUID, "0xff", timeout=0.15)


# ----------------------------------------------------------------------
# D. VOLUME_ID == VOLUME_SEC_ID must not double-write a device
# ----------------------------------------------------------------------
from asha_manager.bluetooth.gatt_manager import GattManager  # noqa: E402
from asha_manager.config.settings import GattManagerSettings  # noqa: E402


class _QuietLogger:
    def __getattr__(self, _name):
        def _noop(*a, **k):
            pass
        return _noop


class _RecordingBackend:
    def __init__(self, ok=True):
        self.calls = []
        self.ok = ok

    def write_characteristic(self, mac, uuid, value, timeout=None):
        self.calls.append({"mac": mac, "uuid": uuid, "value": value,
                           "timeout": timeout})
        return self.ok


class _FakeDeviceManager:
    def __init__(self, devices):
        self.devices = list(devices)
        self.vols = {}

    def list_connected(self):
        return list(self.devices)

    def set_vol(self, mac, vol):
        self.vols[mac] = vol

    def get_vol(self, mac, default):
        return self.vols.get(mac, default)


def _make_gatt_manager(volume_id=UUID, volume_sec_id=UUID,
                       volume_value="0xff", volume_sec_value="0xff",
                       allow=True, freq=2, backend=None, devices=None):
    settings = GattManagerSettings(
        allow=allow,
        trigger_mode="constant",
        trigger_duration=0.005,
        frequency_int=freq,
        batch_per_call_timeout="random:1.0,2.0",
        batch_timeout=15.0,
        max_concurrent=3,
        volume_id=volume_id,
        volume_value=volume_value,
        volume_sec_id=volume_sec_id,
        volume_sec_value=volume_sec_value,
        batch_per_call_timeout_resolved=2.0,
    )
    if backend is None:
        backend = _RecordingBackend()
    if devices is None:
        devices = [
            ("0A:0B:0C:0D:0E:41", "My Hearing Device", "primary"),
            ("AA:BB:CC:DD:EE:FF", "R-Phonak hearing aid", "secondary"),
        ]
    manager = GattManager(settings, _QuietLogger(), backend,
                          _FakeDeviceManager(devices))
    return manager, backend


class TestDuplicateVolumeIds(unittest.TestCase):
    """Item 8/10 of the audit: VOLUME_ID and VOLUME_SEC_ID currently hold
    the SAME UUID.  A device is either primary OR secondary, so each
    connected device must receive exactly one write per poke -- the
    shared UUID must not turn one poke into two WriteValue calls."""

    def test_equal_ids_single_write_per_device_per_poke(self):
        manager, backend = _make_gatt_manager(freq=3)
        manager.trigger_volume()
        per_mac = {}
        for c in backend.calls:
            per_mac.setdefault(c["mac"], []).append(c)
        # Two devices x 3 pokes: exactly 6 writes, 3 per device.
        self.assertEqual(len(backend.calls), 6)
        self.assertEqual(sorted(per_mac), 
                         ["0A:0B:0C:0D:0E:41", "AA:BB:CC:DD:EE:FF"])
        for mac, cs in per_mac.items():
            self.assertEqual(len(cs), 3,
                             "device %s written %d times for 3 pokes"
                             % (mac, len(cs)))
            for c in cs:
                self.assertEqual(c["uuid"], UUID)
                self.assertEqual(c["value"], "0xff")

    def test_distinct_ids_route_by_device_type(self):
        sec_uuid = "00f1ca9e-ab14-41e4-8823-f9e70c7e91df"
        manager, backend = _make_gatt_manager(volume_sec_id=sec_uuid, freq=1)
        manager.trigger_volume()
        by_mac = {c["mac"]: c for c in backend.calls}
        self.assertEqual(by_mac["0A:0B:0C:0D:0E:41"]["uuid"], UUID,
                         "primary must use GATT.Volume.ID")
        self.assertEqual(by_mac["AA:BB:CC:DD:EE:FF"]["uuid"], sec_uuid,
                         "secondary must use GATT.Volume_Sec.ID")
        self.assertEqual(len(backend.calls), 2)

    def test_explicit_trigger_volumes_flow_through(self):
        manager, backend = _make_gatt_manager(freq=1)
        manager.trigger_volume(primary_vol="0x42", secondary_vol="0x21")
        by_mac = {c["mac"]: c for c in backend.calls}
        self.assertEqual(by_mac["0A:0B:0C:0D:0E:41"]["value"], "0x42")
        self.assertEqual(by_mac["AA:BB:CC:DD:EE:FF"]["value"], "0x21")

    def test_gatt_disabled_performs_no_writes(self):
        manager, backend = _make_gatt_manager(allow=False, freq=2)
        manager.trigger_volume()
        self.assertEqual(backend.calls, [])


if __name__ == "__main__":
    unittest.main()
