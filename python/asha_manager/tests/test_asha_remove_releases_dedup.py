"""#21: a device removed by the ASHA sink must be reconnectable on rediscovery.

``Application._on_asha_remove_device`` removes the device from the
DeviceManager itself.  ConnectionMonitor only watches
``device_manager.list_connected()``, so it never publishes
``DeviceDisconnected`` for that device, and the manager's device-loss
cleanup (``BluetoothManager._on_device_disconnected``: scanner processed-set
release, tracer forget, PRIMARY_ONLY obsolete-alternate clear) never ran.
With APP.PROCESSED_TTL=0 the mac stayed in the scanner's processed set
forever and every rediscovery was rejected as "deduplicated".

The partial restart (APP.RECONNECT=true for a primary) clears the
processed set, so the dead end only hits:

* a primary removed with APP.RECONNECT=false (reconnect disabled);
* a secondary removed with RECONN.SECONDARY_ENABLED=false;
* a secondary whose reconnect worker gave up
  (RECONN.SECONDARY_MAX_ATTEMPTS exhausted).

These tests drive the real scanner dispatch gate, the real ConnectTracer,
the real DeviceManager, the real ASHA-remove handler and (for the
exhaustion case) the real SecondaryReconnectionManager worker.
"""

import threading
import unittest
from types import SimpleNamespace
from unittest.mock import Mock

from asha_manager.app.application import Application
from asha_manager.bluetooth.connect_trace import CONNECTED, ConnectTracer
from asha_manager.bluetooth.manager import BluetoothManager
from asha_manager.bluetooth.reconnect import SecondaryReconnectionManager
from asha_manager.bluetooth.scanner import BluetoothScanner
from asha_manager.cli import build_cli_parser
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver
from asha_manager.config.settings import DfuFilterSettings, SecondaryReconnectSettings
from asha_manager.core.events import AshaRemoveDevice
from asha_manager.core.state import RuntimeState
from asha_manager.process.device_manager import DeviceManager

PRIMARY_MAC = "0A:0B:0C:0D:0E:10"
PRIMARY_NAME = "My Hearing Device"
SECONDARY_MAC = "0A:0B:0C:0D:0E:1D"
SECONDARY_NAME = "R-Phonak hearing aid"


class _Logger:
    def __init__(self):
        self.records = []
        self._lock = threading.Lock()

    def _add(self, level, msg, args):
        with self._lock:
            self.records.append((level, msg % args if args else msg))

    def debug(self, msg, *args, **_kw):
        self._add("DEBUG", msg, args)

    def info(self, msg, *args, **_kw):
        self._add("INFO", msg, args)

    def warning(self, msg, *args, **_kw):
        self._add("WARNING", msg, args)

    def error(self, msg, *args, **_kw):
        self._add("ERROR", msg, args)

    def reconn(self, msg, *args, **_kw):
        self._add("RECONN", msg, args)

    def find(self, needle):
        with self._lock:
            return [m for _, m in self.records if needle in m]


class _FakePool:
    def __init__(self):
        self.submitted = []

    def submit(self, fn, *args):
        self.submitted.append(args)


def _device_manager():
    config = ConfigResolver(
        ConfigLoader(vars(build_cli_parser().parse_args([])), file_data={}),
        DEFAULTS)
    lock = Mock()
    lock.get_volume.return_value = None
    return DeviceManager(config, Mock(), lock, RuntimeState())


def _scanner(tracer, device_manager, logger):
    s = BluetoothScanner.__new__(BluetoothScanner)
    s._dfu_profile = DfuFilterSettings()
    s._primary_devices = [PRIMARY_NAME]
    s._secondary_devices = [SECONDARY_NAME]
    s.logger = logger
    s.tracer = tracer
    s._is_connected = device_manager.is_connected
    s._processed = {}
    s._processed_lock = threading.Lock()
    s._processed_ttl = 0  # APP.PROCESSED_TTL default: entries never expire
    s._max_processed_size = 1000
    s._connect_pool = _FakePool()
    return s


class _Harness:
    """Scanner + tracer + DeviceManager + BluetoothManager + Application,
    wired the way bootstrap wires the ASHA-remove path."""

    def __init__(self, *, reconnect_enabled=False, secondary_enabled=False,
                 reconnect_manager=None):
        self.logger = _Logger()
        self.tracer = ConnectTracer(self.logger)
        self.dm = _device_manager()
        self.scanner = _scanner(self.tracer, self.dm, self.logger)
        self.cleared_alternates = []

        mgr = BluetoothManager.__new__(BluetoothManager)
        mgr.logger = self.logger
        mgr.scanner = self.scanner
        mgr.connect_tracer = self.tracer
        mgr.connector = SimpleNamespace(
            clear_obsolete_alternates=lambda: self.cleared_alternates.append(True))
        self.manager = mgr

        self.reconnect_starts = []
        app = Application.__new__(Application)
        app.logger = self.logger
        app.device_manager = self.dm
        app.audio = SimpleNamespace(is_running=lambda: False, stop=lambda: None)
        app.connection_delay = SimpleNamespace(handle_disconnect=lambda dtype, dm: None)
        app.reconnect_manager = reconnect_manager if reconnect_manager is not None else \
            SimpleNamespace(start=lambda mac, name: self.reconnect_starts.append(mac))
        app._reconn_secondary_enabled = secondary_enabled
        app._reconnect_enabled = reconnect_enabled
        app.runtime = SimpleNamespace(request_restart=Mock())
        app.bluetooth = mgr
        self.app = app

    def discover(self, mac, name):
        self.scanner._maybe_dispatch(mac, name)
        return len(self.scanner._connect_pool.submitted)

    def connect(self, mac, name, dtype):
        """First discovery -> dispatch -> connected session."""
        assert self.discover(mac, name) == 1
        self.tracer.set_state(mac, CONNECTED)
        self.dm.add(mac, name, dtype, "0xff")
        assert self.dm.is_connected(mac)
        # While connected, a rediscovery is (correctly) not re-dispatched.
        assert self.discover(mac, name) == 1


class TestAshaRemovedDeviceIsReconnectable(unittest.TestCase):

    def _assert_ignored_before_fix_is_gone(self, h, mac, name):
        self.assertEqual(
            h.discover(mac, name), 2,
            "a device removed by ASHA must be dispatched again when it is "
            "rediscovered; it was left in the scanner processed set")
        self.assertFalse(
            h.logger.find("deduplicated: already in scanner processed set"))
        self.assertTrue(h.logger.find(
            "[RECONNECT] %s (%s) lost: released from scanner dispatch "
            "dedup so rediscovery can reconnect it" % (name, mac)))

    def test_primary_removed_with_reconnect_disabled(self):
        h = _Harness(reconnect_enabled=False)
        h.connect(PRIMARY_MAC, PRIMARY_NAME, "primary")

        h.app._on_asha_remove_device(AshaRemoveDevice(device_name=PRIMARY_NAME))

        self.assertEqual(h.dm.list_connected(), [])
        h.app.runtime.request_restart.assert_not_called()
        self.assertIsNone(h.tracer.get_state(PRIMARY_MAC),
                          "the ended session must also end its tracer state")
        self.assertEqual(h.cleared_alternates, [True],
                         "a removed primary ends the PRIMARY_ONLY episode")
        self._assert_ignored_before_fix_is_gone(h, PRIMARY_MAC, PRIMARY_NAME)

    def test_secondary_removed_with_reconnect_disabled(self):
        h = _Harness(secondary_enabled=False)
        h.connect(SECONDARY_MAC, SECONDARY_NAME, "secondary")

        h.app._on_asha_remove_device(AshaRemoveDevice(device_name=SECONDARY_NAME))

        self.assertEqual(h.dm.list_connected(), [])
        self.assertEqual(h.reconnect_starts, [])
        self.assertEqual(h.cleared_alternates, [],
                         "only a primary ends the PRIMARY_ONLY episode")
        self._assert_ignored_before_fix_is_gone(h, SECONDARY_MAC, SECONDARY_NAME)

    def test_secondary_removed_and_reconnect_attempts_exhausted(self):
        logger = _Logger()
        settings = SecondaryReconnectSettings(
            mode="incremental", initial_delay=0.001, max_delay=0.002,
            max_attempts=2, backoff_multiplier=1.0, retry_attempts=1,
            apply_gatt_on_reconnect=False, partial_restart_clear_devices=True,
            partial_restart_clear_processed=True, volume_sec_value="0xff",
            volume_sec_id="2a01", pool_max_workers=1, enable_async_loop=False,
            use_dbus=True, bt_cmd=["bluetoothctl"], retry_delay=0.0,
            bt_connect_marker="Connection successful",
            bt_already_connected_marker="Already connected",
            bt_verify_cmd="info", bt_connected_marker="Connected: yes",
            total_timeout=0.5, async_timeout_buffer=0.1)
        connects = []
        backend = SimpleNamespace(
            _proxy=object(),
            connect=lambda mac: connects.append(mac) or False,
            is_connected=lambda mac: False)
        reconn = SecondaryReconnectionManager(
            settings, logger, runtime=None, event_bus=Mock(), backend=backend)
        h = _Harness(secondary_enabled=True, reconnect_manager=reconn)
        reconn.logger = h.logger
        reconn.set_device_manager(h.dm)
        h.connect(SECONDARY_MAC, SECONDARY_NAME, "secondary")

        h.app._on_asha_remove_device(AshaRemoveDevice(device_name=SECONDARY_NAME))
        reconn.executor.shutdown(wait=True)  # the real worker runs to give-up

        self.assertEqual(connects, [SECONDARY_MAC, SECONDARY_MAC])
        self.assertTrue(h.logger.find(
            "Giving up reconnection to %s after 2 attempts" % SECONDARY_MAC))
        self.assertEqual(h.dm.list_connected(), [])
        self._assert_ignored_before_fix_is_gone(h, SECONDARY_MAC, SECONDARY_NAME)


if __name__ == "__main__":
    unittest.main()

