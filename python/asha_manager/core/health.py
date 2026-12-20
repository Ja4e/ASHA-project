import threading

from ..config.settings import HealthMonitorSettings, ThreadSettings


class HealthMonitor:
    def __init__(
        self,
        settings: HealthMonitorSettings,
        logger,
        runtime,
        lock_manager,
        device_manager,
        audio_combiner,
        bluetooth_pool,
        thread_settings=None,
    ):
        self._thread_settings = ThreadSettings.capture(thread_settings)
        self.settings = HealthMonitorSettings.capture(settings)
        self.logger = logger
        self.runtime = runtime
        self.lock_manager = lock_manager
        self.device_manager = device_manager
        self.audio_combiner = audio_combiner
        self.bluetooth_pool = bluetooth_pool
        self._stop = threading.Event()
        self._thread = None
        self._lifecycle_lock = threading.Lock()

    def start(self):
        with self._lifecycle_lock:
            if self.settings.interval <= 0:
                return False
            if self._thread is not None and self._thread.is_alive():
                # Includes a worker still stopping after a bounded join.
                return False
            stop = threading.Event()
            self._stop = stop
            worker = threading.Thread(target=self._loop, args=(stop,),
                                      daemon=self._thread_settings.use_daemon_threads, name="health-monitor")
            self._thread = worker
            try:
                worker.start()
            except Exception:
                stop.set()
                self._thread = None
                raise
            return True

    def _loop(self, stop=None):
        # Each worker owns its cancellation event across stop/start races.
        stop = self._stop if stop is None else stop
        failing = False
        while not stop.wait(self.settings.interval):
            # A diagnostic collector must never take the monitor thread down:
            # an escaped exception would end the loop silently and health
            # reporting would stop without a trace.  Report once per failure
            # streak (WARNING with traceback), then demote repeats to DEBUG.
            try:
                self._collect()
            except Exception as exc:
                if failing:
                    self.logger.debug("Health collection still failing: %s", exc)
                else:
                    failing = True
                    self.logger.warning("Health collection failed; will retry next interval: %s",
                                        exc, exc_info=True)
            else:
                failing = False

    def _collect(self):
        # Skip the entire collection (locks + allocations across runtime,
        # lock, device, audio, pool) when DEBUG is off: the result is only
        # consumed by a logger.debug call below.
        try:
            inner = getattr(self.logger, "_logger", self.logger)
            is_enabled = getattr(inner, "isEnabledFor", None)
            if callable(is_enabled):
                import logging as _logging
                if not is_enabled(_logging.DEBUG):
                    return
        except Exception:
            pass
        report = {}
        try:
            report["runtime"] = {
                "asha_started": self.runtime.asha_started,
                "lats": self.runtime.get_latencies(),
                "devices": len(self.runtime.devices),
            }
        except Exception as e:
            self.logger.debug("Health check runtime failed: %s", e)
        try:
            report["lock"] = self.lock_manager.health()
        except Exception as e:
            self.logger.debug("Health check lock failed: %s", e)
        try:
            report["device_manager"] = {
                "primary": self.device_manager.primary_count(),
                "secondary": self.device_manager.secondary_count(),
                "total": self.device_manager.total(),
            }
        except Exception as e:
            self.logger.debug("Health check device_manager failed: %s", e)
        try:
            report["audio"] = self.audio_combiner.health()
        except Exception as e:
            self.logger.debug("Health check audio failed: %s", e)
        try:
            if self.bluetooth_pool:
                report["bluetooth_pool"] = self.bluetooth_pool.health()
        except Exception as e:
            self.logger.debug("Health check bluetooth_pool failed: %s", e)
        self.logger.debug("Health check", extra=report)

    def stop(self):
        with self._lifecycle_lock:
            self._stop.set()
            worker = self._thread
        # Never join while holding the lifecycle lock: collection callbacks
        # may themselves call stop. Self-stop only requests cancellation.
        if worker is None:
            return True
        if worker is threading.current_thread():
            return False
        worker.join(timeout=self.settings.join_timeout)
        alive = worker.is_alive()
        with self._lifecycle_lock:
            if not alive and self._thread is worker:
                self._thread = None
        if alive:
            self.logger.warning("Health monitor did not stop within %.3fs; worker remains owned",
                                self.settings.join_timeout)
        return not alive

