
"""B6: _get_effective_volume consolidation tests.

PRE-B6 STATE (characterized against unmodified code, recorded 2026-09-23):

Three implementations of _get_effective_volume exist:

1. gatt_manager.py  GattManager._get_effective_volume(mac, dtype)
       default = sec if dtype == "secondary" else pri
       if self._loudness: return default
       return self.device_manager.get_vol(mac, default)
2. connector.py     BluetoothConnector._get_effective_volume(mac, dtype)
       byte-identical body to (1).
3. reconnect.py     SecondaryReconnectionManager._get_effective_volume(mac)
       if self._loudness: return sec
       if self.device_manager: return dm.get_vol(mac, sec)
       return sec

DIVERGENCES (all pinned below):
  * API: (mac, dtype) vs (mac) -- reconnect is secondary/reconnect-specific.
  * device_manager guard: ONLY reconnect guards; gatt/connector dereference
    unconditionally, so device_manager=None + not loudness raises
    AttributeError there while reconnect falls back to the secondary value.
    The guard is semantically required for reconnect: its device_manager
    starts as None and is wired later via set_device_manager().
  * The reconnect guard is a TRUTHINESS test (``if self.device_manager:``),
    not an is-None test -- pinned with a falsy-but-present stand-in.
  * Loudness short-circuit order: in all three the loudness check precedes
    any device_manager dereference (dm=None + loudness never raises).

CONSOLIDATION CONTRACT (Phase 2):
  One module-level helper implements the shared selection/loudness/lookup
  core; the reconnect-specific device_manager guard stays in reconnect's
  method (guard-first, provably order-equivalent with the pre-B6
  loudness-first order).  No volume values, scaling, fallback behavior,
  logging, exceptions, or device-type routing change.  All three public
  method signatures stay exactly as they are.
"""

import inspect
import unittest
from pathlib import Path

from asha_manager.bluetooth.connector import BluetoothConnector
from asha_manager.bluetooth.gatt_manager import GattManager
from asha_manager.bluetooth.reconnect import SecondaryReconnectionManager

MAC = "AA:BB:CC:DD:EE:FF"
PRIMARY_DEFAULT = "0x50"
SEC_DEFAULT = "0x30"
STORED = "0x77"


class _VolumeDM:
    """Device-manager stand-in matching DeviceManager.get_vol(mac, default):
    persisted/in-memory layers elided; the mac-keyed lookup with default
    fallback is the only contract the volume path consumes."""

    def __init__(self, volumes=None):
        self.volumes = dict(volumes or {})
        self.calls = []

    def get_vol(self, mac, default):
        self.calls.append((mac, default))
        return self.volumes.get(mac, default)


class _FalsyDM:
    """A device manager that is present but falsy.  Reconnect's guard is
    ``if self.device_manager:`` (truthiness), so a falsy dm must skip the
    lookup exactly like None.  Returns a marker value if ever consulted so
    a wrongly-taken lookup fails loudly."""

    def __init__(self):
        self.calls = []

    def __bool__(self):
        return False

    def get_vol(self, mac, default):
        self.calls.append((mac, default))
        return "0x01-LOOKUP-RAN"


def _make_gatt_manager(dm, loudness=False):
    m = GattManager.__new__(GattManager)
    m._volume_value = PRIMARY_DEFAULT
    m._volume_sec_value = SEC_DEFAULT
    m._loudness = loudness
    m.device_manager = dm
    return m


def _make_connector(dm, loudness=False):
    c = BluetoothConnector.__new__(BluetoothConnector)
    c._volume_value = PRIMARY_DEFAULT
    c._volume_sec_value = SEC_DEFAULT
    c._loudness = loudness
    c.device_manager = dm
    return c


def _make_reconnect(dm, loudness=False):
    r = SecondaryReconnectionManager.__new__(SecondaryReconnectionManager)
    r._volume_sec_value = SEC_DEFAULT
    r._loudness = loudness
    r.device_manager = dm
    return r


class _GattConnectorVolumeContract:
    """Shared contract for the two byte-identical (mac, dtype)
    implementations.  Subclasses supply self._make(dm, loudness)."""

    def _make(self, dm, loudness=False):
        raise NotImplementedError

    def test_primary_uses_stored_volume(self):
        m = self._make(_VolumeDM({MAC: STORED}))
        self.assertEqual(m._get_effective_volume(MAC, "primary"), STORED)

    def test_primary_unknown_mac_falls_back_to_primary_default(self):
        m = self._make(_VolumeDM())
        self.assertEqual(
            m._get_effective_volume(MAC, "primary"), PRIMARY_DEFAULT)

    def test_secondary_uses_stored_volume(self):
        # get_vol is mac-keyed: the same stored volume wins for either dtype.
        m = self._make(_VolumeDM({MAC: STORED}))
        self.assertEqual(m._get_effective_volume(MAC, "secondary"), STORED)

    def test_secondary_unknown_mac_falls_back_to_secondary_default(self):
        m = self._make(_VolumeDM())
        self.assertEqual(
            m._get_effective_volume(MAC, "secondary"), SEC_DEFAULT)

    def test_unknown_dtype_selects_primary_default(self):
        # The dtype conditional is an if/else: anything that is not
        # "secondary" selects the primary default.
        m = self._make(_VolumeDM())
        self.assertEqual(m._get_effective_volume(MAC, "bogus"), PRIMARY_DEFAULT)

    def test_loudness_bypasses_lookup_for_primary(self):
        dm = _VolumeDM({MAC: STORED})
        m = self._make(dm, loudness=True)
        self.assertEqual(m._get_effective_volume(MAC, "primary"),
                         PRIMARY_DEFAULT)
        self.assertEqual(dm.calls, [], "loudness must skip get_vol entirely")

    def test_loudness_bypasses_lookup_for_secondary(self):
        dm = _VolumeDM({MAC: STORED})
        m = self._make(dm, loudness=True)
        self.assertEqual(m._get_effective_volume(MAC, "secondary"),
                         SEC_DEFAULT)
        self.assertEqual(dm.calls, [], "loudness must skip get_vol entirely")

    def test_loudness_short_circuits_before_device_manager_dereference(self):
        # dm=None + loudness must NOT raise: the loudness check precedes
        # any device_manager access in all three pre-B6 implementations.
        m = self._make(None, loudness=True)
        self.assertEqual(m._get_effective_volume(MAC, "primary"),
                         PRIMARY_DEFAULT)
        self.assertEqual(m._get_effective_volume(MAC, "secondary"),
                         SEC_DEFAULT)

    def test_device_manager_none_raises_attribute_error_when_not_loudness(self):
        # THE gatt/connector divergence: no guard, so dm=None with live
        # lookup raises AttributeError.  B6 must preserve this exception
        # (type and message), not silently turn it into a fallback.
        m = self._make(None, loudness=False)
        with self.assertRaises(AttributeError) as ctx:
            m._get_effective_volume(MAC, "primary")
        self.assertIn("'NoneType' object has no attribute 'get_vol'",
                      str(ctx.exception))

    def test_get_vol_receives_mac_and_selected_default(self):
        dm = _VolumeDM()
        m = self._make(dm)
        m._get_effective_volume(MAC, "primary")
        m._get_effective_volume(MAC, "secondary")
        self.assertEqual(
            dm.calls, [(MAC, PRIMARY_DEFAULT), (MAC, SEC_DEFAULT)])


class TestGattManagerEffectiveVolumeCharacterization(
        _GattConnectorVolumeContract, unittest.TestCase):
    """Characterization of GattManager._get_effective_volume (pre-B6)."""

    def _make(self, dm, loudness=False):
        return _make_gatt_manager(dm, loudness)


class TestConnectorEffectiveVolumeCharacterization(
        _GattConnectorVolumeContract, unittest.TestCase):
    """Characterization of BluetoothConnector._get_effective_volume
    (pre-B6, byte-identical to the GattManager implementation)."""

    def _make(self, dm, loudness=False):
        return _make_connector(dm, loudness)


class TestReconnectEffectiveVolumeCharacterization(unittest.TestCase):
    """Characterization of SecondaryReconnectionManager._get_effective_volume
    (pre-B6): secondary-only, mac-only API, guarded device_manager."""

    def test_returns_stored_volume(self):
        r = _make_reconnect(_VolumeDM({MAC: STORED}))
        self.assertEqual(r._get_effective_volume(MAC), STORED)

    def test_unknown_mac_returns_secondary_default(self):
        r = _make_reconnect(_VolumeDM())
        self.assertEqual(r._get_effective_volume(MAC), SEC_DEFAULT)

    def test_loudness_returns_secondary_value_bypassing_lookup(self):
        dm = _VolumeDM({MAC: STORED})
        r = _make_reconnect(dm, loudness=True)
        self.assertEqual(r._get_effective_volume(MAC), SEC_DEFAULT)
        self.assertEqual(dm.calls, [], "loudness must skip get_vol entirely")

    def test_device_manager_none_returns_secondary_value(self):
        # THE reconnect-specific divergence: the guard makes dm=None a
        # clean secondary fallback where gatt/connector would raise.
        r = _make_reconnect(None, loudness=False)
        self.assertEqual(r._get_effective_volume(MAC), SEC_DEFAULT)

    def test_device_manager_none_with_loudness_returns_secondary_value(self):
        r = _make_reconnect(None, loudness=True)
        self.assertEqual(r._get_effective_volume(MAC), SEC_DEFAULT)

    def test_falsy_device_manager_skips_lookup(self):
        # The guard is a truthiness test, not an is-None test.
        dm = _FalsyDM()
        r = _make_reconnect(dm, loudness=False)
        self.assertEqual(r._get_effective_volume(MAC), SEC_DEFAULT)
        self.assertEqual(dm.calls, [], "falsy dm must skip get_vol")

    def test_get_vol_receives_mac_and_secondary_default(self):
        dm = _VolumeDM()
        r = _make_reconnect(dm)
        r._get_effective_volume(MAC)
        self.assertEqual(dm.calls, [(MAC, SEC_DEFAULT)])

    def test_method_signature_is_mac_only(self):
        # Exact pre-B6 signature string (self included, as Python renders
        # it for a plain unbound function).
        sig = inspect.signature(
            SecondaryReconnectionManager._get_effective_volume)
        self.assertEqual(str(sig), "(self, mac: str) -> str")


class TestPreConsolidationDivergence(unittest.TestCase):
    """Pins that exist ONLY because the three implementations diverge.
    They document the pre-B6 state; if a divergence is intentionally
    resolved by B6, the pin is updated explicitly with a comment naming
    the decision -- never silently."""

    def test_missing_device_manager_gatt_connector_raise_reconnect_falls_back(
            self):
        # Same logical state (dm=None, loudness off, unknown mac), three
        # implementations, two distinct observable behaviors.
        g = _make_gatt_manager(None)
        c = _make_connector(None)
        r = _make_reconnect(None)
        with self.assertRaises(AttributeError):
            g._get_effective_volume(MAC, "primary")
        with self.assertRaises(AttributeError):
            c._get_effective_volume(MAC, "secondary")
        self.assertEqual(r._get_effective_volume(MAC), SEC_DEFAULT)

    def test_method_signatures_are_as_shipped(self):
        # API-stability baseline for the B6 regression claim
        # "no accidental API/signature change occurred".
        self.assertEqual(
            str(inspect.signature(GattManager._get_effective_volume)),
            "(self, mac, dtype)")
        self.assertEqual(
            str(inspect.signature(BluetoothConnector._get_effective_volume)),
            "(self, mac, dtype)")
        self.assertEqual(
            str(inspect.signature(
                SecondaryReconnectionManager._get_effective_volume)),
            "(self, mac: str) -> str")


class TestConsolidationWiring(unittest.TestCase):
    """B6 Phase 2 regression pins: one shared helper, three delegating
    methods, no signature drift, reconnect guard intact.  These tests
    fail if a pre-B6 local implementation is restored or the wiring to
    the canonical helper is lost."""

    def test_exactly_one_shared_helper_definition(self):
        # Exactly one production `def _effective_volume`, in
        # volume_selection.py (its owner since the architecture remediation
        # moved it out of connector.py; tests excluded from the scan).
        import asha_manager
        bluetooth_dir = Path(asha_manager.__file__).parent / "bluetooth"
        hits = []
        for path in sorted(bluetooth_dir.rglob("*.py")):
            if "__pycache__" in path.parts:
                continue
            count = path.read_text(encoding="utf-8").count(
                "def _effective_volume")
            if count:
                hits.append((path.name, count))
        self.assertEqual(hits, [("volume_selection.py", 1)])

    def test_helper_is_module_level_function_in_connector(self):
        # connector.py keeps a deliberate re-export so the historical
        # import path (and the identity pins below) keep working.
        import asha_manager.bluetooth.connector as connector_mod
        self.assertTrue(inspect.isfunction(connector_mod._effective_volume))
        self.assertNotIn("_effective_volume", BluetoothConnector.__dict__)

    def test_all_three_modules_share_one_function_object(self):
        import asha_manager.bluetooth.connector as connector_mod
        import asha_manager.bluetooth.gatt_manager as gatt_mod
        import asha_manager.bluetooth.reconnect as reconnect_mod
        import asha_manager.bluetooth.volume_selection as owner_mod
        canonical = owner_mod._effective_volume
        self.assertIs(connector_mod._effective_volume, canonical)
        self.assertIs(gatt_mod._effective_volume, canonical)
        self.assertIs(reconnect_mod._effective_volume, canonical)

    def test_each_method_delegates_to_the_shared_helper(self):
        # Needle includes "return " so the method's own
        # "def _get_effective_volume(" line cannot satisfy the check
        # (found via the M1 mutation run: the bare helper name is a
        # substring of the method name itself).
        for cls in (GattManager, BluetoothConnector,
                    SecondaryReconnectionManager):
            src = inspect.getsource(cls._get_effective_volume)
            self.assertIn("return _effective_volume(", src,
                          "%s._get_effective_volume must delegate" % cls.__name__)

    def test_reconnect_guard_preserved_in_method_source(self):
        # The reconnect-specific device_manager guard must stay in the
        # reconnect method (semantically required: device_manager starts
        # as None until set_device_manager() wires it).
        src = inspect.getsource(
            SecondaryReconnectionManager._get_effective_volume)
        self.assertIn("if not self.device_manager:", src)


if __name__ == "__main__":
    unittest.main()
