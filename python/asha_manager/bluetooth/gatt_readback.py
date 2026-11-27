"""One device snapshot per GTK window/connection; never a write-value cache."""
from ..config.settings import ManualGattSettings
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
import threading
import time
from ..core.events import GattReadbackUpdated
from .gatt_outcome import GattOutcome as Outcome, report

@dataclass(frozen=True)
class ReadbackRow:
    request_id: int
    mac: str
    name: str
    uuid: str
    state: str
    value: bytes | None = None
    message: str = ''
    backend: str = ''
    elapsed: float = 0.0
    outcome: str = ''

class GattReadbackController:
    def __init__(self, config, backend, devices, events, logger):
        self.config, self.backend, self.devices = config, backend, devices
        self.events, self.logger = events, logger
        self._settings = ManualGattSettings.from_config(config)
        self._lock = threading.RLock()
        self._executor = ThreadPoolExecutor(max_workers=1, thread_name_prefix='gtk-readback')
        self._ready = self._visible = self._closed = False
        self._seen = {}
        self._rows = {}
        self._sequence = 0
        self._subscriptions = [
            events.subscribe('DeviceConnected', lambda e: self.refresh()),
            events.subscribe('DeviceReconnected', lambda e: self.refresh()),
            events.subscribe('DeviceDisconnected', self._disconnected),
        ]

    def _publish(self):
        self.events.publish(GattReadbackUpdated(rows=tuple(self._rows.values())))

    def open_window(self):
        with self._lock:
            if self._closed:
                return
            self._visible = True
            self._seen.clear()
            self._rows.clear()
            self._publish()
        self.refresh()

    def close_window(self):
        with self._lock:
            self._visible = False
            self._seen.clear()
            self._rows.clear()

    def start(self):
        with self._lock:
            if self._closed:
                return
            self._ready = True
        self.refresh()

    def pause(self):
        with self._lock:
            self._ready = False
            self._seen.clear()
            self._rows.clear()
            if self._closed:
                return
            if self._visible:
                self._publish()
            barrier = self._executor.submit(lambda: None)
        barrier.result()

    def shutdown(self):
        self.pause()
        with self._lock:
            self._closed = True
        for unsubscribe in self._subscriptions:
            unsubscribe()
        self._subscriptions.clear()
        self._executor.shutdown(wait=True, cancel_futures=True)

    def _disconnected(self, event):
        with self._lock:
            self._seen.pop(event.mac, None)
            self._rows.pop(event.mac, None)
            if self._visible:
                self._publish()

    def refresh(self):
        with self._lock:
            if not self._ready or not self._visible or self._closed:
                return
            for mac, name, dtype in self.devices.list_connected():
                if mac in self._seen:
                    continue
                self._sequence += 1
                rid = self._sequence
                self._seen[mac] = rid
                key = 'VOLUME_SEC_ID' if dtype == 'secondary' else 'VOLUME_ID'
                uuid = self._settings[key]
                row = ReadbackRow(rid, mac, name, uuid, 'reading', backend=type(self.backend).__name__)
                self._rows[mac] = row
                self._executor.submit(self._read, row)
            self._publish()

    def _read(self, row):
        with self._lock:
            if (not self._ready or not self._visible or self._closed
                    or self._seen.get(row.mac) != row.request_id):
                        return
        start = time.monotonic()
        attempted = False
        try:
            timeout = self._settings.read_timeout
            if not ManualGattSettings.valid_seconds('read_timeout', timeout):
                raise ValueError('Invalid GTK.GATT.READ_TIMEOUT')
            if getattr(self.backend, 'supports_gatt_read', True) is False:
                raise NotImplementedError('GATT readback is unsupported by this backend')
            attempted = True
            data = self.backend.read_characteristic(row.mac, row.uuid, timeout=timeout)
            if not isinstance(data, (bytes, bytearray)):
                raise TypeError('Read returned no byte value')
            state, value, message = 'obtained', bytes(data), ''
        except NotImplementedError as exc:
            state, value, message = 'unsupported', None, str(exc)
        except TimeoutError as exc:
            state, value, message = 'timeout', None, str(exc)
        except Exception as exc:
            state, value, message = 'unconfirmed', None, str(exc)
        outcome = (Outcome.READBACK_OBTAINED if state == 'obtained'
                   else Outcome.NOT_ATTEMPTED if not attempted else Outcome.UNCONFIRMED)
        result = ReadbackRow(row.request_id, row.mac, row.name, row.uuid,
                             state, value, message, row.backend, time.monotonic()-start, outcome.value)
        # The submitted future is never inspected, so nothing after the try
        # above may raise unobserved: a failed outcome report must not stop
        # the row from being published, and a failed publish must be logged.
        try:
            report(self.events, self.logger, outcome, request_id=row.request_id,
                   source='gtk-readback', operation='read', mac=row.mac, uuid=row.uuid,
                   backend=row.backend, elapsed=result.elapsed, repetition=1,
                   read_value=value, message=message)
        except Exception:
            self.logger.exception('[GATT-READBACK] outcome report failed request=%s mac=%s',
                                  row.request_id, row.mac)
        self.logger.info('[GATT-READBACK] request=%s mac=%s uuid=%s state=%s elapsed=%.3f',
                         row.request_id, row.mac, row.uuid, state, result.elapsed)
        try:
            with self._lock:
                if (not self._visible or not self._ready or self._closed
                        or self._seen.get(row.mac) != row.request_id):
                            return
                self._rows[row.mac] = result
                self._publish()
        except Exception:
            self.logger.exception('[GATT-READBACK] publishing result failed request=%s mac=%s',
                                  row.request_id, row.mac)

