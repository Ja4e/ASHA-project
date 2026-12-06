import re
import threading
import time
from collections.abc import Callable

from ..config.settings import BluetoothCacheSettings
from ..process import cached_cmd


class DeviceEnumerationError(RuntimeError):
    """The known-device command timed out, could not start or exited nonzero."""


class BluetoothCache:
    def __init__(self, settings: BluetoothCacheSettings, logger, dbus_backend=None, cmd_settings=None):
        # One validated, frozen snapshot; operations never reread configuration.
        self._settings = BluetoothCacheSettings.capture(settings)
        self.logger = logger
        self.dbus_backend = dbus_backend
        self._bt_cmd = self._settings.bluetoothctl_cmd
        self._devices_command = self._settings.devices_command
        self._fetch_wait_timeout = self._settings.fetch_wait_timeout
        self._device_pattern = re.compile(self._settings.device_pattern)
        if self._device_pattern.groups < 3:
            raise ValueError('REGEX.DEVICE_PATTERN requires at least three capture groups')
        self.cache = {}
        self._lock = threading.Lock()
        self._fetching = False
        self._fetch_cond = threading.Condition(self._lock)
        self._cmd_settings = cmd_settings

    @property
    def settings(self) -> BluetoothCacheSettings:
        return self._settings

    @property
    def ttl(self) -> float:
        return self._settings.ttl

    @property
    def negative_ttl(self) -> float:
        return self._settings.negative_ttl

    def get_devices(self, force_refresh: bool = False) -> dict[str, str]:
        def fetch():
            if self.dbus_backend is not None:
                return self.dbus_backend.scan_devices()
            argv = list(self._bt_cmd) + [self._devices_command]
            out = cached_cmd(argv, ttl=0, cmd_settings=self._cmd_settings, require_success=True)
            if out is None:
                # A timeout, launch failure or nonzero exit is a failed fetch
                # (BT_CACHE.NEGATIVE_TTL), not a successful empty device list.
                raise DeviceEnumerationError(f"{' '.join(argv)!r} did not complete successfully")
            return self._parse_devices(out, self._device_pattern)

        return self._cached_query("devices", fetch, force_refresh)

    _FETCH_FAILED = object()  # sentinel for failed fetch

    def _cached_query(self, key: str, fetch_fn: Callable, force_refresh: bool) -> dict[str, str]:
        policy = self._settings  # one frozen snapshot for the whole operation
        ttl, negative_ttl = policy.ttl, policy.negative_ttl
        with self._lock:
            now = time.monotonic()
            if not force_refresh and key in self.cache:
                ts, val = self.cache[key]
                if val is not self._FETCH_FAILED and val is not None and (now - ts) < ttl:
                    return val
                if val is self._FETCH_FAILED and (now - ts) < negative_ttl:
                    return {}
            while self._fetching:
                if not self._fetch_cond.wait(timeout=policy.fetch_wait_timeout):
                    self.logger.warning("BluetoothCache fetch timed out; returning stale cache")
                    ts, val = self.cache.get(key, (0, None))
                    return val if val is not None and val is not self._FETCH_FAILED else {}
                now = time.monotonic()
                if key in self.cache and not force_refresh:
                    ts, val = self.cache[key]
                    if val is not self._FETCH_FAILED and val is not None and (now - ts) < ttl:
                        return val
                    if val is self._FETCH_FAILED and (now - ts) < negative_ttl:
                        return {}
            self._fetching = True
        data = None
        try:
            data = fetch_fn()
        except Exception as e:
            self.logger.warning("BluetoothCache fetch failed: %s", e)
            data = self._FETCH_FAILED
        finally:
            with self._lock:
                self.cache[key] = (time.monotonic(), data)
                self._fetching = False
                self._fetch_cond.notify_all()
        return data if data is not None and data is not self._FETCH_FAILED else {}

    @staticmethod
    def _parse_devices(output: str, device_pattern) -> dict[str, str]:
        if output is None:
            return {}
        devices = {}
        for line in output.splitlines():
            m = device_pattern.match(line.strip())
            if m:
                devices[m.group(1)] = m.group(3)
        return devices
