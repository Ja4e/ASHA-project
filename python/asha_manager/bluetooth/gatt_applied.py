"""GUI cache of backend-confirmed writes. Never issues a device read/write."""
from dataclasses import dataclass
import re
import threading
from ..core.events import GattAppliedValueUpdated

@dataclass(frozen=True)
class AppliedValue:
    mac: str
    name: str
    uuid: str
    value: bytes | None
    state: str

class GattAppliedValueController:
    def __init__(self, config, backend, devices, events, logger):
        self.config, self.devices, self.events = config, devices, events
        # The validated manual UUIDs are captured once (the
        # values the manual controller writes); refresh no longer reads config.
        from ..config.settings import ManualGattSettings
        manual = ManualGattSettings.from_config(config)
        self._uuid_by_type = {'primary': manual.volume_id, 'secondary': manual.volume_sec_id}
        self._lock = threading.RLock()
        self._values = {}
        self._visible = self._ready = self._closed = False
        self._subscriptions = [
            events.subscribe('GattOperationResult', self._written),
            events.subscribe('DeviceConnected', lambda e: self.refresh()),
            events.subscribe('DeviceReconnected', lambda e: self.refresh()),
            events.subscribe('DeviceDisconnected', lambda e: self.refresh()),
        ]

    @staticmethod
    def _key(mac, uuid):
        return str(mac).strip().lower(), str(uuid).strip().lower()

    def _written(self, event):
        if event.operation != 'write' or event.outcome != 'BACKEND_CONFIRMED':
            return
        value = event.requested_value
        if (not event.mac or not event.uuid or not isinstance(value, str)
                or re.fullmatch(r'(?:0[xX])?[0-9a-fA-F]{2}', value.strip()) is None):
            return
        with self._lock:
            if self._closed:
                return
            self._values[self._key(event.mac, event.uuid)] = bytes([int(value.strip(), 16)])
        self.refresh()

    def refresh(self):
        with self._lock:
            if self._closed or not self._ready or not self._visible:
                return
            rows = []
            for mac, name, dtype in self.devices.list_connected():
                uuid = self._uuid_by_type['secondary' if dtype == 'secondary' else 'primary']
                value = self._values.get(self._key(mac, uuid))
                rows.append(AppliedValue(mac, name, uuid, value,
                                         'applied' if value is not None else 'waiting'))
            self.events.publish(GattAppliedValueUpdated(rows=tuple(rows)))

    def open_window(self):
        with self._lock:
            self._visible = True
        self.refresh()

    def close_window(self):
        with self._lock:
            self._visible = False

    def start(self):
        with self._lock:
            self._ready = True
        self.refresh()

    def pause(self):
        with self._lock:
            self._ready = False

    def shutdown(self):
        with self._lock:
            self._closed = True
            self._ready = self._visible = False
        for unsubscribe in self._subscriptions:
            unsubscribe()
        self._subscriptions.clear()

