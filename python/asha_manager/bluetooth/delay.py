import threading
import time

from ..config.settings import ConnectionDelaySettings


class ConnectionDelayManager:
    """Polled deadline gate; no timer thread, callback or blocking join."""
    def __init__(self, settings: ConnectionDelaySettings, logger, cli_args=None):
        self.settings = ConnectionDelaySettings.capture(settings)
        self.logger = logger
        self.seconds = self.settings.connection_seconds
        self.enabled = self.settings.enabled
        self._active = False
        self._deadline = 0.0
        self._timer_lock = threading.Lock()
        # cli_args remains a compatibility parameter; sources are resolved once.

    def _eligible(self, dtype, dm):
        if not self.enabled:
            return False
        if self.settings.apply_to != "all" and dtype != self.settings.apply_to:
            return False
        if self.settings.only_after_both and not (dm.primary_count() >= 1 and dm.secondary_count() >= 1):
            return False
        return True

    def _active_locked(self):
        if self._active and time.monotonic() >= self._deadline:
            self._active = False
            self.logger.delay("Connection delay completed")
        return self._active

    def should_apply(self, dtype, dm):
        if not self._eligible(dtype, dm):
            return False
        with self._timer_lock:
            return not self._active_locked()

    def start(self, dtype, dm):
        if not self._eligible(dtype, dm):
            return False
        with self._timer_lock:
            # Recheck atomically: simultaneous connection completions must not
            # keep extending the same active gate.
            if self._active_locked():
                return False
            self._deadline = time.monotonic() + self.seconds
            self._active = self.seconds > 0
            self.logger.delay("Starting %ss connection delay", self.seconds)
            return True

    def is_active(self) -> bool:
        with self._timer_lock:
            return self._active_locked()

    def reset(self):
        with self._timer_lock:
            self._active = False
            self._deadline = 0.0

    def handle_disconnect(self, dtype, dm):
        if not self.enabled or not self.settings.reset_after_disconnect or dm is None:
            return
        self.reset()
        self.logger.delay("Delay reset after disconnect")

