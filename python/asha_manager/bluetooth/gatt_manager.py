from ..config.settings import GattManagerSettings
from .gatt import GATTOperationBatcher
import time
from .gatt_outcome import GattOutcome as Outcome, report, request_id
# Shared effective-volume core (canonical module-level helper in
# connector.py).  connector.py imports nothing from this module, so the
# edge is acyclic.  The method below keeps its (mac, dtype) signature and
# only delegates.
from .volume_selection import _effective_volume


class GattManager:
    def __init__(self, settings: GattManagerSettings, logger, backend, device_manager, event_bus=None):
        self.event_bus = event_bus
        self.settings = settings
        self.logger = logger
        self.backend = backend
        self.device_manager = device_manager
        self._batcher = GATTOperationBatcher(settings, logger, settings.batch_per_call_timeout_resolved)
        self._loudness = False
        self._volume_value = settings.volume_value
        self._volume_sec_value = settings.volume_sec_value

    def set_loudness(self, loudness):
        self._loudness = loudness

    def trigger_volume(self, primary_vol=None, secondary_vol=None):
        rid = request_id('gatt-batch')
        def record(outcome, **fields):
            return report(self.event_bus, self.logger, outcome, request_id=rid,
                          source='gatt-batch', operation='write', backend=type(self.backend).__name__, **fields)
        if not self.settings.allow:
            record(Outcome.NOT_ATTEMPTED, message="GATT operations disabled")
            self.logger.warning("GATT volume trigger skipped: GATT operations disabled")
            return
        devices = self.device_manager.list_connected()
        if not devices:
            record(Outcome.NOT_ATTEMPTED, message="No connected devices")
            self.logger.gatt("GATT volume trigger: no connected devices")
            return
        mode = self.settings.trigger_mode
        duration = self.settings.trigger_duration
        freq = self.settings.frequency_int

        def task(mac, name, dtype, stop_event, timeout_per_call):
            if primary_vol is not None and dtype == "primary":
                vol = primary_vol
            elif secondary_vol is not None and dtype == "secondary":
                vol = secondary_vol
            else:
                vol = self._get_effective_volume(mac, dtype)
            uuid = self.settings.volume_id if dtype == "primary" else self.settings.volume_sec_id
            for i in range(1, freq + 1):
                if stop_event.is_set():
                    record(Outcome.NOT_ATTEMPTED, mac=mac, uuid=uuid, repetition=i, message='Batch cancelled')
                    return
                # Increment mode increases the wait time each iteration.
                wait_time = duration * i if mode == "increment" else duration
                if stop_event.wait(wait_time):
                    record(Outcome.NOT_ATTEMPTED, mac=mac, uuid=uuid, repetition=i, message='Batch cancelled')
                    return
                if stop_event.is_set():
                    record(Outcome.NOT_ATTEMPTED, mac=mac, uuid=uuid, repetition=i, message='Batch cancelled')
                    return
                started = time.monotonic()
                try:
                    ok = self.backend.write_characteristic(mac, uuid, vol, timeout=timeout_per_call)
                except Exception as exc:
                    record(Outcome.UNCONFIRMED, mac=mac, uuid=uuid, requested_value=vol,
                           repetition=i, elapsed=time.monotonic()-started, message=str(exc))
                    raise
                record(Outcome.BACKEND_CONFIRMED if ok else Outcome.UNCONFIRMED,
                       mac=mac, uuid=uuid, requested_value=vol, repetition=i,
                       elapsed=time.monotonic()-started)
                if not ok:
                    return # no further repetitions after an unconfirmed operation
                self.device_manager.set_vol(mac, vol)
                self.logger.gatt("GATT volume written to %s (%s): %s", name, dtype, vol)

        self._batcher.batch_gatt(devices, task, self.settings.batch_per_call_timeout_resolved)

    def _get_effective_volume(self, mac, dtype):
        # Shared core; the (mac, dtype) signature is unchanged.
        return _effective_volume(
            mac, dtype,
            primary_value=self._volume_value,
            secondary_value=self._volume_sec_value,
            loudness=self._loudness,
            device_manager=self.device_manager)

    def shutdown(self):
        self._batcher.shutdown()
