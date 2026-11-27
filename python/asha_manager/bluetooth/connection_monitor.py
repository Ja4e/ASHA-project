import threading
import time

from ..config.settings import ConnectionMonitorSettings, ThreadSettings
from ..core.events import DeviceDisconnected


class ConnectionMonitor:
    def __init__(self, settings: ConnectionMonitorSettings, backend, device_manager, event_bus, logger, thread_settings=None):
        self._thread_settings = ThreadSettings.capture(thread_settings)
        self.settings = ConnectionMonitorSettings.capture(settings)
        self.backend = backend
        self.device_manager = device_manager
        self.event_bus = event_bus
        self.logger = logger
        self._stop = threading.Event()
        self._thread = None
        self._lifecycle_lock = threading.Lock()
        self._last_check = {}
        self._check_ttl = self.settings.check_ttl
        self._join_timeout = self.settings.join_timeout

    def start(self):
        with self._lifecycle_lock:
            if self._thread is not None and self._thread.is_alive():
                return False
            stop = threading.Event()
            worker = threading.Thread(target=self._loop, args=(stop,), daemon=self._thread_settings.use_daemon_threads)
            self._stop = stop
            self._thread = worker
            try:
                worker.start()
            except Exception:
                stop.set()
                # Never forget a worker that started before reporting failure.
                if not worker.is_alive():
                    self._thread = None
                raise
            return True

    def stop(self):
        with self._lifecycle_lock:
            self._stop.set()
            worker = self._thread
        if worker is None:
            return True
        # Callbacks may request stop from the worker itself. Joins must also
        # remain outside the lock so those callbacks cannot deadlock shutdown.
        if worker is threading.current_thread():
            return False
        worker.join(timeout=self._join_timeout)
        alive = worker.is_alive()
        with self._lifecycle_lock:
            if not alive and self._thread is worker:
                self._thread = None
        if alive:
            self.logger.warning("Connection monitor did not stop within %.3fs; worker remains owned",
                                self._join_timeout)
        return not alive

    def _loop(self, stop=None):
        # A retiring worker never observes a replacement session's event.
        stop = self._stop if stop is None else stop
        while not stop.is_set():
            try:
                now = time.monotonic()
                connected = self.device_manager.list_connected()
                # _last_check is only meaningful for currently
                # connected devices -- it is a "last verified-connected"
                # timestamp, and the loop below only ever visits macs from
                # list_connected().  Devices removed through other
                # lifecycle paths (connector replace-on-connect,
                # ASHA-critical clear_all, manual remove, partial-restart
                # clear_all) never reach this monitor's own loss branch,
                # so without reconciliation their entries would survive
                # forever -- one leaked mac per RPA churn generation.
                # An entry whose mac is absent from list_connected() is
                # dead by definition: no future iteration can read it and
                # the loss-path pop can never fire for it.  Pure stale
                # bookkeeping: check_ttl, loss detection, the double-check
                # and DeviceDisconnected publication below are untouched.
                connected_macs = {mac for mac, _, _ in connected}
                for stale_mac in list(self._last_check):
                    if stale_mac not in connected_macs:
                        del self._last_check[stale_mac]
                for mac, name, dtype in connected:
                    last = self._last_check.get(mac)
                    if last is not None and now - last < self._check_ttl:
                        continue
                    confirmed_connected = False
                    try:
                        for _ in range(self.settings.loss_confirmation_checks):
                            if stop.is_set():
                                return
                            confirmed_connected = bool(self.backend.is_connected(mac))
                            if stop.is_set():
                                return
                            if confirmed_connected:
                                break
                    except Exception as exc:
                        # One device whose check raises (D-Bus call timeout, a
                        # transport error for that mac) is UNKNOWN, never lost:
                        # leave it and its timestamp alone, and keep checking
                        # the remaining devices -- aborting the whole pass
                        # would let a failing device hide every later device's
                        # real disconnect.
                        self.logger.error("Connection check for %s failed (state unknown, not treated as lost): %s",
                                          name, exc, exc_info=True)
                        continue
                    if not confirmed_connected:
                        self.logger.warning("Device %s connection not confirmed after %s checks",
                                            name, self.settings.loss_confirmation_checks)
                        self.device_manager.remove(mac)
                        self._last_check.pop(mac, None)
                        self.event_bus.publish(DeviceDisconnected(mac=mac, device_name=name, dtype=dtype))
                        continue
                    # Only update timestamp after we confirm it's still connected.
                    # If we update before checking, a rapid disconnect/reconnect is invisible.
                    self._last_check[mac] = now
            except Exception as e:
                self.logger.error("Unhandled error in connection monitor loop: %s", e, exc_info=True)
            sleep_time = (
                self.settings.active_sleep
                if self.device_manager.primary_count() > 0 or self.device_manager.secondary_count() > 0
                else self.settings.idle_sleep
            )
            stop.wait(sleep_time)
