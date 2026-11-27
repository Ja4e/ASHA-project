from ..config.settings import DeviceCapacitySettings
import threading
import time
from dataclasses import dataclass, field


@dataclass(slots=True)
class DeviceInfo:
    mac: str
    name: str
    dtype: str  # "primary" or "secondary"
    volume: str
    last_seen: float = field(default_factory=time.monotonic)


class DeviceManager:
    """Tracks connected devices, their types, volumes, and slot reservations.
    Keeps RuntimeState in sync and delegates persistent volume storage to
    ProcessLockManager."""

    def __init__(self, config, logger, lock_manager, runtime):
        self._capacity_settings = DeviceCapacitySettings.from_config(config)
        self.config = config
        self.logger = logger
        self.lock_manager = lock_manager
        self.runtime = runtime
        self._devices: dict[str, DeviceInfo] = {}
        self._lock = threading.RLock()
        self._pcount = 0
        self._scount = 0
        self._pending_macs: dict[str, str] = {}
        self._volumes: dict[str, str] = {}
        for field_name in self._capacity_settings.CONFIG_KEYS:
            setattr(self, '_' + field_name, getattr(self._capacity_settings, field_name))

    def reserve_slot(self, mac: str, dtype: str) -> bool:
        """Reserve a slot for a pending connection. Returns True if a slot is
        available, False otherwise."""
        with self._lock:
            if mac in self._pending_macs:
                return True
            total = self._pcount + self._scount + len(self._pending_macs)
            if total >= self._max_devices:
                return False
            if dtype == "secondary":
                effective_max_sec = (
                    self._secondary_single_device_max
                    if self._secondary_single_device_mode
                    else self._secondary_max_connections
                )
                sec_pending = sum(1 for d in self._pending_macs.values() if d == "secondary")
                if effective_max_sec > 0 and self._scount + sec_pending >= effective_max_sec:
                    return False
            self._pending_macs[mac] = dtype
            return True

    def is_full(self) -> bool:
        """True when every APP.MAX_DEVICES slot is taken by a connected or pending
        application-managed device.

        Only devices this application manages are counted: other Bluetooth
        devices that happen to be connected to the host (headphones, a
        keyboard) are not in this table and never occupy a slot.
        """
        with self._lock:
            return len(self._devices) + len(self._pending_macs) >= self._max_devices

    def release_slot(self, mac: str):
        """Release a previously reserved slot."""
        with self._lock:
            self._pending_macs.pop(mac, None)

    def add(self, mac: str, name: str, dtype: str, default_vol: str, reserved: bool = False):
        """Register a newly connected device and update counts.
        If reserved=True, consumes the pending reservation."""
        with self._lock:
            old = self._devices.pop(mac, None)
            if old:
                if old.dtype == "primary":
                    self._pcount -= 1
                else:
                    self._scount -= 1
            if reserved:
                self._pending_macs.pop(mac, None)
            if dtype == "primary":
                self._pcount += 1
            else:
                self._scount += 1
            self._devices[mac] = DeviceInfo(mac, name, dtype, default_vol)
            # Same critical section as the device table: a concurrent remove() of
            # this mac can no longer delete the runtime entry of a device that was
            # re-added in between.  Lock order is always DeviceManager -> runtime;
            # RuntimeState never calls back into the DeviceManager.
            self.runtime.upsert_device(mac, connected=True, paired=True)

    def remove(self, mac: str) -> DeviceInfo | None:
        """Remove a device and update counts. Returns the removed DeviceInfo or None."""
        with self._lock:
            dev = self._devices.pop(mac, None)
            if dev:
                if dev.dtype == "primary":
                    self._pcount -= 1
                else:
                    self._scount -= 1
                self.runtime.remove_device(mac)
        return dev

    def clear_all(self):
        """Remove all devices (used during partial restart)."""
        with self._lock:
            macs = list(self._devices.keys())
            self._devices.clear()
            self._pcount = 0
            self._scount = 0
            self._pending_macs.clear()
            with self.runtime._lock:
                for mac in macs:
                    self.runtime.remove_device(mac)

    def find_device_by_name(self, name: str) -> DeviceInfo | None:
        """Return the first device whose name matches exactly."""
        with self._lock:
            for dev in self._devices.values():
                if dev.name == name:
                    return dev
        return None

    def is_connected(self, mac: str) -> bool:
        """True if the device is currently tracked as connected."""
        with self._lock:
            return mac in self._devices

    def list_connected(self) -> list[tuple[str, str, str]]:
        """Return a list of (mac, name, dtype) for all connected devices."""
        with self._lock:
            return [(d.mac, d.name, d.dtype) for d in self._devices.values()]

    def primary_count(self) -> int:
        """Number of connected primary devices."""
        with self._lock:
            return self._pcount

    def secondary_count(self) -> int:
        """Number of connected secondary devices."""
        with self._lock:
            return self._scount

    def total(self) -> int:
        """Total number of connected devices."""
        with self._lock:
            return len(self._devices)

    def get_vol(self, mac: str, default: str) -> str:
        """Get the effective volume for a device, consulting persistent storage first."""
        if not self._per_device_volume:
            return default
        persisted = self.lock_manager.get_volume(mac)
        if persisted is not None:
            return persisted
        with self._lock:
            return self._volumes.get(mac, default)

    def set_vol(self, mac: str, vol: str):
        """Set the volume for a device, both in memory and persistent storage."""
        with self._lock:
            self._volumes[mac] = vol
        self.lock_manager.set_volume(mac, vol)

    def get_device_type(self, mac: str) -> str | None:
        """Return the dtype ('primary' or 'secondary') of a connected device, or None."""
        with self._lock:
            dev = self._devices.get(mac)
            return dev.dtype if dev else None
