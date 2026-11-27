"""Independent GTK GATT requests; no automatic-ASHA timing/settings reuse."""
from concurrent.futures import ThreadPoolExecutor
import re
import threading
import time
from .gatt_outcome import GattOutcome as Outcome, report

from ..config.settings import ManualGattSettings, ManualGattTextSettings
from ..core.events import ManualGattResult


class GattReadiness(str):
    """Readiness text (GTK.GATT_* texts) carrying the controller's decision in
    ``ready``; consumers must use the flag, never the configurable wording."""

    def __new__(cls, text, ready=False):
        value = super().__new__(cls, text)
        value.ready = bool(ready)
        return value


class ManualGattController:
    # Registry-default texts for instances built without __init__.
    _texts = ManualGattTextSettings()

    def __init__(self, config, backend, device_manager, event_bus, logger):
        self.config = config
        self.backend = backend
        self.devices = device_manager
        self.events = event_bus
        self.logger = logger
        self._cached_settings = self._load_settings()
        # Visible readiness/status text, captured once.
        self._texts = ManualGattTextSettings.from_config(config)
        self._executor = ThreadPoolExecutor(max_workers=1, thread_name_prefix='gtk-gatt')
        self._lock = threading.Lock()
        self._pending = None
        self._accepting = False  # Open only after the Bluetooth startup barrier.
        self._closed = False

    def start(self):
        with self._lock:
            if not self._closed:
                self._accepting = True
        self._publish_readiness()

    def pause(self):
        """Cancel unsent work and drain the current call before backend teardown."""
        with self._lock:
            self._accepting = False
            if self._pending is not None:
                self._pending.set()
            if self._closed:
                return
            barrier = self._executor.submit(lambda: None)
        self._publish_readiness()
        barrier.result()

    def shutdown(self):
        self.pause()
        with self._lock:
            self._closed = True
        self._executor.shutdown(wait=True, cancel_futures=True)

    def readiness(self):
        """Local readiness only; never probes the device or submits a write.
        Returns a GattReadiness whose ``ready`` flag is the decision."""
        texts = self._texts
        with self._lock:
            if self._closed or not self._accepting:
                return GattReadiness(texts.busy_text)
        try:
            settings = self._settings()
        except Exception as exc:
            return GattReadiness(f'{texts.settings_error_prefix}: {exc}')
        if not settings.allow:
            return GattReadiness(texts.disabled_text)
        if not self.devices.list_connected():
            return GattReadiness(texts.no_devices_text)
        return GattReadiness(texts.ready_text, ready=True)

    def _publish_readiness(self):
        self.events.publish(ManualGattResult(state='readiness', message=self.readiness()))

    def _settings(self):
        return self._cached_settings

    def _load_settings(self):
        # ManualGattSettings validates every field.
        return ManualGattSettings.from_config(self.config)

    @staticmethod
    def valid_volume(volume):
        # ASHA volume is one byte. Do not silently truncate arbitrary hex input.
        return isinstance(volume, str) and re.fullmatch(ManualGattSettings.VOLUME_PATTERN, volume) is not None

    def _status(self, request_id, volume, state, message, outcome=Outcome.NOT_ATTEMPTED):
        if outcome == Outcome.NOT_ATTEMPTED:
            report(self.events, self.logger, outcome, request_id=request_id,
                   source='gtk-manual', operation='write', requested_value=volume,
                   backend=type(self.backend).__name__, message=message)
        self.events.publish(ManualGattResult(request_id=request_id, volume=volume,
                                             state=state, message=message, outcome=outcome.value))

    def _device_status(self, request_id, volume, mac, name, state, message,
                       outcome=Outcome.NOT_ATTEMPTED):
        """One device's per-device result row; never replaces the aggregate."""
        self.events.publish(ManualGattResult(request_id=request_id, volume=volume,
                                             state=state, message=message,
                                             outcome=outcome.value,
                                             mac=mac, device_name=name))

    def submit(self, volume='', request_id=0):
        texts = self._texts
        try:
            settings = self._settings()
            volume = (volume or settings.volume_value).strip()
            if not self.valid_volume(volume):
                raise ValueError(texts.invalid_volume_status)
        except Exception as exc:
            self._status(request_id, volume, 'failed', str(exc))
            return None
        if not settings.allow:
            self._status(request_id, volume, 'disabled', texts.disabled_status)
            return None
        snapshot = self.devices.list_connected()
        if not snapshot:
            self._status(request_id, volume, 'skipped', texts.no_devices_status)
            return None
        with self._lock:
            if self._closed or not self._accepting:
                future = None
            else:
                # Serialize writes; newer clicks supersede unsent repetitions.
                # An already submitted D-Bus write cannot be undone remotely.
                if self._pending is not None:
                    self._pending.set()
                cancel = threading.Event()
                self._pending = cancel
                future = self._executor.submit(self._run, snapshot, settings,
                                               volume, request_id, cancel)
        if future is None:
            self._status(request_id, volume, 'skipped', texts.busy_status)
        return future

    def _run(self, devices, settings, volume, request_id, cancel):
        """One manual request across every connected device.

        Dual-device contract: each device is addressed by its MAC identity
        (never by enumeration order), results and errors are reported per
        device, and one device's failure never hides another device's result
        -- a failing device is recorded and dropped from the remaining
        repetitions while the others keep going.  A removed or disconnected
        device is skipped instead of receiving a stale write.  The aggregate
        status is 'completed' only when every device's writes succeeded;
        otherwise it is 'failed' with a per-device summary in the message.
        """
        texts = self._texts
        written = 0
        outcome = Outcome.NOT_ATTEMPTED
        order = [(mac, name, dtype) for mac, name, dtype in devices]
        # mac -> {'ok', 'name', 'detail'}: per-device bookkeeping, keyed by
        # the device's actual identity.
        results = {mac: {'ok': True, 'name': name, 'detail': ''}
                   for mac, name, _dtype in order}
        try:
            for repeat in range(1, settings.frequency_int + 1):
                delay = settings.trigger_duration
                if settings.trigger_mode == 'increment':
                    delay *= repeat
                if cancel.is_set() or (delay > 0 and cancel.wait(delay)):
                    self._status(request_id, volume, 'superseded', texts.superseded_status)
                    return
                pending = [(mac, name, dtype) for mac, name, dtype in order
                           if results[mac]['ok']]
                if not pending:
                    break  # every device already failed and was reported
                for mac, name, dtype in pending:
                    outcome = Outcome.NOT_ATTEMPTED
                    if cancel.is_set():
                        self._status(request_id, volume, 'superseded', texts.superseded_status)
                        return
                    if not any(d[0] == mac for d in self.devices.list_connected()):
                        detail = f'{texts.disconnected_status}: {mac}'
                        results[mac].update(ok=False, detail=detail)
                        self.logger.warning('[MANUAL-GATT] %s: %s', name, detail)
                        self._device_status(request_id, volume, mac, name,
                                            'failed', detail)
                        continue
                    uuid = settings.volume_sec_id if dtype == 'secondary' else settings.volume_id
                    self.logger.gatt('[MANUAL-GATT] writing %s to %s repeat=%s/%s',
                                     volume, mac, repeat, settings.frequency_int)
                    started = time.monotonic()
                    outcome = Outcome.UNCONFIRMED
                    try:
                        ok = self.backend.write_manual_characteristic(
                            mac, uuid, volume, timeout=settings.write_timeout)
                    except Exception as exc:
                        report(self.events, self.logger, outcome,
                               request_id=request_id, source='gtk-manual', operation='write',
                               mac=mac, uuid=uuid, backend=type(self.backend).__name__,
                               elapsed=time.monotonic()-started, repetition=repeat,
                               requested_value=volume, message=str(exc))
                        results[mac].update(ok=False, detail=str(exc))
                        self._device_status(request_id, volume, mac, name, 'failed',
                                            f'{texts.unconfirmed_prefix}: {exc}', outcome)
                        continue
                    outcome = Outcome.BACKEND_CONFIRMED if ok else Outcome.UNCONFIRMED
                    report(self.events, self.logger, outcome,
                           request_id=request_id, source='gtk-manual', operation='write',
                           mac=mac, uuid=uuid, backend=type(self.backend).__name__,
                           elapsed=time.monotonic()-started, repetition=repeat,
                           requested_value=volume)
                    if not ok:
                        # Includes indeterminate failures: never add an automatic retry.
                        results[mac].update(ok=False, detail=texts.unconfirmed_stop_status)
                        self._device_status(request_id, volume, mac, name, 'failed',
                                            f'{texts.unconfirmed_prefix}: '
                                            f'{texts.unconfirmed_stop_status}', outcome)
                        continue
                    written += 1
                    self.devices.set_vol(mac, volume)
                    self.logger.gatt('[MANUAL-GATT] write completed for %s (%s): %s', name, dtype, volume)
            failed = [(mac, row) for mac, row in results.items() if not row['ok']]
            if failed:
                # Every device's result stays visible: successes through the
                # written count, failures verbatim per device.  The prefix
                # stays outcome-honest: NOTHING was ever attempted -> the
                # not-attempted prefix; something completed -> bookkeeping;
                # otherwise the unconfirmed prefix.
                summary = '; '.join(
                    f"{row['name'] or mac}: {row['detail']}" for mac, row in results.items())
                aggregate = Outcome.BACKEND_CONFIRMED if written else outcome
                self.logger.warning(
                    '[MANUAL-GATT] request did not complete for every device; no automatic '
                    'retry: %s', summary)
                if written:
                    prefix = texts.bookkeeping_error_prefix
                elif outcome == Outcome.NOT_ATTEMPTED:
                    prefix = texts.not_attempted_prefix
                else:
                    prefix = texts.unconfirmed_prefix
                self._status(request_id, volume, 'failed',
                             f'{prefix}: {written} write(s) completed; {summary}',
                             aggregate)
            else:
                self._status(request_id, volume, 'completed',
                             texts.completed_template.format(volume=volume, written=written),
                             Outcome.BACKEND_CONFIRMED)
        except Exception as exc:
            self.logger.warning('[MANUAL-GATT] request did not complete normally; no automatic retry: %s', exc)
            prefix = (texts.bookkeeping_error_prefix if outcome == Outcome.BACKEND_CONFIRMED
                      else texts.not_attempted_prefix if outcome == Outcome.NOT_ATTEMPTED
                      else texts.unconfirmed_prefix)
            self._status(request_id, volume, 'failed', f'{prefix}: {exc}', outcome)

