from ...config.defaults import DEFAULTS
from ...config.settings import BluetoothctlDeviceCommandSettings, ConnectionVerificationSettings
from ...process import cached_cmd
from ..bluetoothctl.pool import BluetoothctlPool
from ..cache import BluetoothCache
from ..dbus_property import read_device_property_bool
from .base import BluetoothBackend


class BluetoothctlBackend(BluetoothBackend):
    def __init__(self, pool: BluetoothctlPool, cache: BluetoothCache, config, logger, cmd_settings=None):
        self._verification = ConnectionVerificationSettings.from_config(config)
        self._device_commands = BluetoothctlDeviceCommandSettings.from_config(config)
        self.pool = pool
        self.cache = cache
        self.config = config
        self.logger = logger
        self._cmd_settings = cmd_settings
        self._bt_cmd = list(self._verification.argv)
        self._connect_marker = config.get("BTP.CONNECT_MARKER", str, DEFAULTS['BTP']['CONNECT_MARKER'])
        self._already_connected_marker = config.get("BTP.ALREADY_CONNECTED_MARKER", str, DEFAULTS['BTP']['ALREADY_CONNECTED_MARKER'])
        self._disconnect_cmd = self._device_commands.disconnect_cmd
        self._remove_cmd = self._device_commands.remove_cmd
        # NOTE: the former _verify_cmd/_connected_marker attributes (copies of
        # ConnectionVerificationSettings.verify_cmd/connected_marker) were
        # write-only: is_connected() reads the frozen settings object directly
        # (2026-10 audit, revalidated 2026-10-22).
        self._connect_cmd = config.get("BTP.CONNECT_CMD", str, DEFAULTS['BTP']['CONNECT_CMD'])

    def connect(self, mac: str) -> bool:
        out = (
            cached_cmd(
                self._bt_cmd + [self._connect_cmd, mac], 
                ttl=0, cmd_settings=self._cmd_settings
            )
            or ""
        )
        return self._connect_marker in out or self._already_connected_marker in out

    def disconnect(self, mac: str) -> None:
        cached_cmd(
            self._bt_cmd + [self._disconnect_cmd, mac], 
                ttl=0, cmd_settings=self._cmd_settings
        )

    def remove(self, mac: str) -> None:
        cached_cmd(
            self._bt_cmd + [self._remove_cmd, mac], 
                ttl=0, cmd_settings=self._cmd_settings
        )

    def is_connected(self, mac: str) -> bool:
        info = (
            cached_cmd(
                self._verification.command(mac), 
                ttl=0, cmd_settings=self._cmd_settings
            )
            or ""
        )
        return self._verification.is_connected(info)

    def services_resolved(self, mac: str) -> bool | None:
        """Authoritative Device1.ServicesResolved via the system-bus CLI.

        Ground truth from the real machine (12 consecutive raw `info`
        dumps) proved `bluetoothctl info` never prints this property,
        and an already-connected restart can never re-echo the `[CHG]`
        notification -- so the D-Bus property is the only observation
        that works in both scenarios.  Returns True/False when the
        property was read and None when unobservable (no busctl/
        dbus-send/gdbus, device object missing, timeout) -- callers
        fall back to the bluetoothctl text poll in that case.
        """
        return read_device_property_bool(mac, "ServicesResolved", logger=self.logger)

    def scan_devices(self):
        return self.cache.get_devices()

    def write_characteristic(self, mac: str, uuid: str, value: str, timeout: float | None = None) -> bool:
        return self.pool.execute(mac, uuid, value, timeout)

    def close_pool(self, permanent: bool = True):
        """Close the shared bluetoothctl pool, if present."""
        if self.pool:
            self.pool.close_all(permanent=permanent)

    def stop(self):
        """Service shutdown hook."""
        self.close_pool()

    def health(self) -> dict:
        return {"backend": "bluetoothctl", "pool": self.pool.health()}
