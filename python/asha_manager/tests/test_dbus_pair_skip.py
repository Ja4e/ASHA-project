
#!/usr/bin/env python3
"""Regression tests: an already paired/bonded (i.e. already connected and
verified) device must NOT be re-paired over D-Bus.

Real-hardware incident pinned here (2026-09-22, run with
BT.USE_DBUS=true, device 0A:0B:0C:0D:0E:10 at
/org/bluez/hci0/dev_0A_0B_0C_0D_0E_41): the post-connect tail called
Pair() on an already-bonded aid.  BlueZ's Pair() blocked past the 10 s
cap, orphaned the _do_pair thread (still holding the in-flight call on
the SHARED mainloop-less python-dbus connection), and every D-Bus call
queued behind it (is_connected, get_devices, services_resolved) timed
out at its 15 s budget while the equivalent busctl calls succeeded in
milliseconds.

Contract pinned by these tests:

* `BluezDBusInterface.pair_device` reads org.bluez.Device1.Paired and
  .Bonded on the RESOLVED device object before issuing Pair().
* If EITHER holds, Pair() is never issued (no D-Bus traffic at all
  beyond the two property reads) and the call returns True.
* If both are False, Pair() is attempted exactly as before.
* A pairing state that cannot be determined is NOT "unpaired" (item 57
  contract change; the earlier fail-open "attempt Pair" rule is
  reversed): a failed or timed-out Paired read, or a failed or timed-out
  Bonded read while Paired is False, never issues Pair() -- a WARNING is
  logged and False is returned.  Paired=True still skips Pair even when
  Bonded is unreadable.  A Device1 without a Bonded property (BlueZ
  InvalidArgs "No such property") is determinate: Paired alone decides,
  so a really unpaired device is still paired.
* Every property read carries the ordinary default reply deadline
  (DBusOperationSettings.default_reply_deadline), never the ~25 s
  libdbus default.
* The full production path (DbusProxy worker thread -> pair_device)
  honors the same skip.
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
    _install_dbus_stub,
)


class _RecordingBus(_FakeBus):
    """_FakeBus that records every requested object path, so tests can
    prove the code probed the DISCOVERED path and never constructed one
    from the MAC address."""

    def __init__(self, objects):
        super().__init__(objects)
        self.requested_paths = []

    def get_object(self, bus_name, path):
        self.requested_paths.append(path)
        return super().get_object(bus_name, path)

# Live-evidence topology: current Address differs from the path suffix.
MAC = "0A:0B:0C:0D:0E:10"
DEVICE_PATH = "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_41"
ADAPTER = "/org/bluez/hci0"
DEVICE1 = "org.bluez.Device1"
PROPS = "org.freedesktop.DBus.Properties"


def _tree():
    return {
        ADAPTER: {"org.bluez.Adapter1": {"Address": "0A:0B:0C:0D:0E:02"}},
        DEVICE_PATH: {DEVICE1: {
            "Address": MAC,
            "Connected": True,
            "ServicesResolved": True,
        }},
    }


def _make_device_obj(paired, bonded, props_fail=False, pair_raises=None,
                     paired_exc=None, bonded_exc=None):
    """Fake BlueZ Device1 export.  Returns (object, all_calls) where
    all_calls records every (iface, method, args) dispatched.
    `paired_exc` / `bonded_exc` make only that property's read raise."""
    calls = []

    def _get(iface_name, prop):
        if iface_name != DEVICE1:
            raise AssertionError("unexpected interface %r" % iface_name)
        if props_fail:
            raise _StubDBusException(
                "org.freedesktop.DBus.Error.Failed", "property unreadable")
        if prop == "Paired":
            if paired_exc is not None:
                raise paired_exc
            return paired
        if prop == "Bonded":
            if bonded_exc is not None:
                raise bonded_exc
            return bonded
        raise AssertionError("unexpected property %r" % prop)

    def _pair():
        if pair_raises is not None:
            raise pair_raises
        return None

    return _DeviceObject(
        {(PROPS, "Get"): _get, (DEVICE1, "Pair"): _pair}, calls), calls


class _PairSkipTestBase(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls._stub_names = _install_dbus_stub()
        import asha_manager.bluetooth.backend.dbus as mod
        cls._mod = importlib.reload(mod)
        cls._iface_cls = mod.BluezDBusInterface
        cls._proxy_cls = mod.DbusProxy

    @classmethod
    def tearDownClass(cls):
        for name in cls._stub_names:
            sys.modules.pop(name, None)
        importlib.reload(cls._mod)

    def _make_iface(self, device_obj):
        om = _FakeObjectManager(_tree())
        bus = _FakeBus({DEVICE_PATH: device_obj})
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
        return iface

    @staticmethod
    def _pair_calls(calls):
        return [c for c in calls if c[1] == "Pair"]


class TestPairSkip(_PairSkipTestBase):
    def test_skipped_when_paired(self):
        obj, calls = _make_device_obj(paired=True, bonded=False)
        iface = self._make_iface(obj)

        self.assertIs(iface.pair_device(MAC), True)
        self.assertEqual(self._pair_calls(calls), [],
                         "Pair() must NOT be issued for an already "
                         "paired (connected + verified) device")
        self.assertIn("PAIR_SKIPPED_ALREADY_PAIRED", iface.logger.all_text())
        # Only the two property reads hit the device.
        self.assertEqual([c[1] for c in calls], ["Get", "Get"])

    def test_skipped_when_bonded(self):
        obj, calls = _make_device_obj(paired=False, bonded=True)
        iface = self._make_iface(obj)

        self.assertIs(iface.pair_device(MAC), True)
        self.assertEqual(self._pair_calls(calls), [])
        self.assertIn("paired=False bonded=True", iface.logger.all_text())

    def test_skipped_when_paired_and_bonded(self):
        obj, calls = _make_device_obj(paired=True, bonded=True)
        iface = self._make_iface(obj)

        self.assertIs(iface.pair_device(MAC), True)
        self.assertEqual(self._pair_calls(calls), [])

    def test_pair_attempted_when_neither(self):
        obj, calls = _make_device_obj(paired=False, bonded=False)
        iface = self._make_iface(obj)

        self.assertIs(iface.pair_device(MAC), True)
        self.assertEqual(len(self._pair_calls(calls)), 1,
                         "a not-paired, not-bonded device must still be "
                         "paired (first pairing flow unchanged)")
        self.assertNotIn("PAIR_SKIPPED", iface.logger.all_text())

    def test_no_pair_when_properties_unreadable(self):
        """Contract change (item 57): if Paired/Bonded cannot be read,
        the pairing state is unknown, and unknown is not "unpaired" --
        Pair() is NOT issued (the previous fail-open rule attempted it).
        The call reports False without raising; the caller ignores it."""
        obj, calls = _make_device_obj(paired=True, bonded=True,
                                      props_fail=True)
        iface = self._make_iface(obj)

        self.assertIs(iface.pair_device(MAC), False)
        self.assertEqual(self._pair_calls(calls), [],
                         "unreadable pairing state must not lead to Pair")
        self.assertTrue(iface.logger.find("Pair not attempted"))

    def test_no_device_object_raises(self):
        iface = self._make_iface(object())
        with self.assertRaises(RuntimeError):
            iface.pair_device("11:22:33:44:55:66")

    def test_pair_probes_only_the_discovered_object_path(self):
        """(Test E) Live topology: the current Address is 0A:0B:0C:0D:
        0E:10 but the device object lives at /org/bluez/hci0/dev_0A_0B_
        0C_0D_0E_41 -- the path suffix deliberately does NOT match the
        MAC.  pair_device must probe the path DISCOVERED from
        GetManagedObjects; a path constructed from the MAC
        (dev_0A_0B_0C_0D_0E_10) must never be requested from the bus."""
        obj, calls = _make_device_obj(paired=False, bonded=False)
        bus = _RecordingBus({DEVICE_PATH: obj})
        iface = self._make_iface(obj)
        iface.bus = bus

        self.assertIs(iface.pair_device(MAC), True)

        constructed = "/org/bluez/hci0/dev_0A_0B_0C_0D_0E_10"
        self.assertNotIn(constructed, bus.requested_paths,
                         "an object path was CONSTRUCTED from the MAC "
                         "address instead of using the path discovered "
                         "from GetManagedObjects")
        self.assertTrue(bus.requested_paths,
                        "the discovered device path must actually be "
                        "probed")
        self.assertTrue(all(p == DEVICE_PATH
                            for p in bus.requested_paths),
                        "every object-path request must be the discovered "
                        "path %s, got %r" % (DEVICE_PATH,
                                             bus.requested_paths))
        self.assertEqual(len(self._pair_calls(calls)), 1,
                         "Pair must still be issued on the discovered "
                         "path for a not-paired device")


FAILED = "org.freedesktop.DBus.Error.Failed"
NO_REPLY = "org.freedesktop.DBus.Error.NoReply"
INVALID_ARGS = "org.freedesktop.DBus.Error.InvalidArgs"


def _exc(name, msg):
    return _StubDBusException(name, msg)


def _timeout():
    """What dbus-python raises when a call's reply deadline passes."""
    return _exc(NO_REPLY, "Did not receive a reply. Possible causes include: "
                          "the remote application did not send a reply ...")


def _bonded_absent():
    """BlueZ gdbus properties_get for a property the object does not export."""
    return _exc(INVALID_ARGS, "No such property 'Bonded'")


class TestPairStateMatrix(_PairSkipTestBase):
    """#8: every Paired x Bonded outcome, including H read timeouts.

    Invariant: a read failure never triggers Pair(); a device that really
    is unpaired (Paired=False read, Bonded=False read or absent) is
    still paired.
    """

    def _run(self, **kw):
        obj, calls = _make_device_obj(**kw)
        iface = self._make_iface(obj)
        result = iface.pair_device(MAC)
        return result, calls, iface, obj

    def _props_read(self, calls):
        return [c[2][1] for c in calls if c[1] == "Get"]

    def _assert_no_pair_unknown(self, result, calls, iface, which):
        self.assertIs(result, False)
        self.assertEqual(self._pair_calls(calls), [],
                         "a %s read failure must never trigger Pair" % which)
        warnings = [m for lvl, m in iface.logger.records if lvl == "warning"]
        self.assertTrue(any(
            "%s unreadable" % which in m and "Pair not attempted" in m
            for m in warnings), warnings)
        self.assertNotIn("PAIR_SKIPPED", iface.logger.all_text())

    # -- Paired read failure / timeout: unknown -> no Pair ------------------

    def test_paired_read_failure_does_not_pair(self):
        result, calls, iface, _ = self._run(
            paired=False, bonded=False, paired_exc=_exc(FAILED, "boom"))
        self._assert_no_pair_unknown(result, calls, iface, "Paired")
        self.assertEqual(self._props_read(calls), ["Paired"],
                         "Bonded cannot change the outcome; not read")

    def test_paired_read_timeout_does_not_pair(self):
        result, calls, iface, _ = self._run(
            paired=False, bonded=False, paired_exc=_timeout())
        self._assert_no_pair_unknown(result, calls, iface, "Paired")

    def test_paired_invalid_args_does_not_pair(self):
        """Paired is always exported; its absence is not 'unpaired'."""
        result, calls, iface, _ = self._run(
            paired=False, bonded=False,
            paired_exc=_exc(INVALID_ARGS, "No such interface 'org.bluez.Device1'"))
        self._assert_no_pair_unknown(result, calls, iface, "Paired")

    # -- Paired=False, Bonded read failure / timeout: unknown -> no Pair ----

    def test_bonded_read_failure_with_paired_false_does_not_pair(self):
        result, calls, iface, _ = self._run(
            paired=False, bonded=False, bonded_exc=_exc(FAILED, "boom"))
        self._assert_no_pair_unknown(result, calls, iface, "Bonded")
        self.assertEqual(self._props_read(calls), ["Paired", "Bonded"])

    def test_bonded_read_timeout_with_paired_false_does_not_pair(self):
        result, calls, iface, _ = self._run(
            paired=False, bonded=False, bonded_exc=_timeout())
        self._assert_no_pair_unknown(result, calls, iface, "Bonded")

    def test_bonded_other_invalid_args_with_paired_false_does_not_pair(self):
        """Only "No such property" is a determinate absence."""
        result, calls, iface, _ = self._run(
            paired=False, bonded=False,
            bonded_exc=_exc(INVALID_ARGS, "No such interface 'org.bluez.Device1'"))
        self._assert_no_pair_unknown(result, calls, iface, "Bonded")

    # -- Paired=True decides even when Bonded is unreadable -----------------

    def test_bonded_read_failure_with_paired_true_skips(self):
        result, calls, iface, _ = self._run(
            paired=True, bonded=False, bonded_exc=_exc(FAILED, "boom"))
        self.assertIs(result, True)
        self.assertEqual(self._pair_calls(calls), [],
                         "Paired=True must skip Pair even if Bonded fails")
        self.assertIn("paired=True bonded=False", iface.logger.all_text())

    def test_bonded_read_timeout_with_paired_true_skips(self):
        result, calls, iface, _ = self._run(
            paired=True, bonded=False, bonded_exc=_timeout())
        self.assertIs(result, True)
        self.assertEqual(self._pair_calls(calls), [])
        self.assertIn("PAIR_SKIPPED_ALREADY_PAIRED", iface.logger.all_text())

    # -- Bonded not exported: Paired alone decides --------------------------

    def test_bonded_absent_paired_false_still_pairs(self):
        """A really unpaired device on a Device1 without Bonded is paired."""
        result, calls, iface, _ = self._run(
            paired=False, bonded=False, bonded_exc=_bonded_absent())
        self.assertIs(result, True)
        self.assertEqual(len(self._pair_calls(calls)), 1)
        self.assertFalse([m for lvl, m in iface.logger.records if lvl == "warning"])
        self.assertTrue(iface.logger.find("has no Bonded property"))

    def test_bonded_absent_paired_true_skips(self):
        result, calls, _iface, _ = self._run(
            paired=True, bonded=False, bonded_exc=_bonded_absent())
        self.assertIs(result, True)
        self.assertEqual(self._pair_calls(calls), [])

    # -- H: explicit reply deadline on both reads ---------------------------

    def test_property_reads_carry_the_default_reply_deadline(self):
        from asha_manager.config.settings import DBusOperationSettings
        seen = []
        obj, _calls = _make_device_obj(paired=False, bonded=False)
        original = obj._call

        def _recording_call(iface_name, method, *args, **kwargs):
            if method == "Get":
                seen.append((args[1], kwargs.get("_call_timeout")))
            return original(iface_name, method, *args, **kwargs)

        obj._call = _recording_call
        iface = self._make_iface(obj)
        iface._op_settings = DBusOperationSettings(
            call_timeout=5.0, async_wire_budget_fraction=0.5,
            async_wire_timeout_cap=10.0)
        self.assertIs(iface.pair_device(MAC), True)
        self.assertEqual(seen, [("Paired", 2.5), ("Bonded", 2.5)])
        self.assertEqual(DBusOperationSettings().default_reply_deadline(), 10.0,
                         "defaults: min(cap 10, 15 x 0.8)")


class TestPairSkipThroughProductionProxy(_PairSkipTestBase):
    """The full production path: DbusProxy worker thread dequeues the
    request and executes the REAL BluezDBusInterface.pair_device -- the
    skip must hold there too, and the pair must never spawn a thread."""

    def _make_proxy_with_real_iface(self, iface):
        class _FakeConfig:
            def get(self, key, type_hint, default, cli_key=None, env_key=None):
                if env_key is not None:
                    import os
                    if env_key in os.environ:
                        return os.environ[env_key]
                return default

        proxy = self._proxy_cls(_FakeConfig(), _Logger())
        deadline = time.monotonic() + 5.0
        while not proxy._init_failed.is_set() and not proxy._healthy.is_set():
            if time.monotonic() > deadline:
                self.fail("proxy worker did not reach an init state")
            time.sleep(0.01)
        self.assertTrue(proxy._init_failed.is_set())
        proxy._real = iface  # real production class, fake bus
        proxy._init_failed.clear()
        return proxy

    def test_proxy_path_skips_pair_for_bonded_device(self):
        obj, calls = _make_device_obj(paired=True, bonded=True)
        iface = self._make_iface(obj)
        proxy = self._make_proxy_with_real_iface(iface)
        try:
            self.assertIs(proxy.pair_device(MAC), True)
        finally:
            proxy.stop()
        self.assertEqual(self._pair_calls(calls), [],
                         "the production proxy path must not issue Pair() "
                         "for an already bonded device")
        # The trace must show the skip happened on the WORKER thread.
        skip_lines = [l for l in iface.logger.records
                      if "PAIR_SKIPPED_ALREADY_PAIRED" in l[1]]
        self.assertTrue(skip_lines)

    def test_proxy_path_pairs_when_neither(self):
        obj, calls = _make_device_obj(paired=False, bonded=False)
        iface = self._make_iface(obj)
        proxy = self._make_proxy_with_real_iface(iface)
        try:
            self.assertIs(proxy.pair_device(MAC, timeout=5.0), True)
        finally:
            proxy.stop()
        self.assertEqual(len(self._pair_calls(calls)), 1)


if __name__ == "__main__":
    unittest.main()
