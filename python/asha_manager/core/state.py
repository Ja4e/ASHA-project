import threading
import time
from dataclasses import dataclass, field


@dataclass(slots=True)
class DeviceState:
    mac: str
    connected: bool = False
    paired: bool = False
    last_seen: float = field(default_factory=time.monotonic)
    # NOTE (2026-10 audit, revalidated 2026-10-22): the former battery,
    # latency_left, latency_right and reconnect_attempts fields had zero
    # readers and writers (upsert_device callers pass connected/paired only;
    # no serialization iterates DeviceState fields). Latencies live in
    # RuntimeState.current_lat1/2; battery is reported by the sink's stdout
    # parser without a state slot.


class RuntimeState:
    def __init__(self):
        self.shutdown_event = threading.Event()
        self.restart_requested = threading.Event()
        self.gtk_ui = None
        self.asha_handle = None  # must be protected by asha_lock
        self.asha_started = False  # must be protected by asha_lock
        self.current_lat1 = 0
        self.current_lat2 = 0
        self.devices: dict[str, DeviceState] = {}
        self._lock = threading.RLock()  # protects devices, latencies
        self.asha_lock = threading.RLock()  # protects asha_handle, asha_started

    def upsert_device(self, mac: str, **kwargs) -> DeviceState:
        with self._lock:
            dev = self.devices.get(mac)
            if dev is None:
                dev = DeviceState(mac=mac)
                self.devices[mac] = dev
            for k, v in kwargs.items():
                setattr(dev, k, v)
            dev.last_seen = time.monotonic()
            return dev

    def remove_device(self, mac: str) -> None:
        with self._lock:
            self.devices.pop(mac, None)

    def set_latencies(self, lat1: int, lat2: int):
        with self._lock:
            self.current_lat1 = lat1
            self.current_lat2 = lat2

    def get_latencies(self) -> tuple[int, int]:
        with self._lock:
            return self.current_lat1, self.current_lat2

    def request_restart(self):
        self.restart_requested.set()
