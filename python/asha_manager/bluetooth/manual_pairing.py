"""Explicit, bounded manual-style pairing experiment; no bond removal."""
import threading
import time
from ..config.settings import ManualPairingSettings


class ManualPairingWorkflow:
    INITIAL_DELAY = ManualPairingSettings().initial_delay

    def __init__(self, proxy, logger, settings=None):
        self.settings = settings or ManualPairingSettings()
        self.INITIAL_DELAY = self.settings.initial_delay
        self.proxy = proxy
        self.logger = logger
        self.lock = threading.Lock()
        self.attempted = set()
        self.unknown = False

    def run(self, mac, cancelled):
        while not self.lock.acquire(timeout=self.settings.lock_poll_interval):
            if cancelled():
                return False
        try:
            if cancelled() or self.unknown or mac in self.attempted:
                return False
            self.attempted.add(mac)
            self.logger.info('[MANUAL-PAIR] %s single attempt t=%.6f', mac, time.monotonic())
            try:
                result = self.proxy.manual_pair_device(mac)
            except Exception:
                # Pre-submission property errors are handled by the backend.
                # A lost proxy reply may hide a submitted call: stay conservative.
                self.unknown = True
                raise
            if result == 'success':
                return self.proxy.is_connected(mac)
            return False
        finally:
            self.lock.release()

