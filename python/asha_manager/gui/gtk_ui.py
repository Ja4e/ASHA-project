"""Backward-compatible shim - GtkUI now delegates to GtkUIManager.

Existing code that imports GtkUI and calls .run() / .stop() continues
to work.  The actual GTK lifecycle is managed by GtkUIManager in
gtk_manager.py.
"""
from .gtk_manager import GtkUIManager, HAS_GTK
from ..config.settings import GtkSettings


class GtkUI:
    """Backward-compatible wrapper around GtkUIManager."""

    def __init__(self, config, logger, runtime, device_manager,
                 event_bus, audio_combiner, save_callback=None):
        settings = GtkSettings.from_config(config)
        self._poll_interval = settings.ui_poll_interval
        self._manager = GtkUIManager(
            config, logger, runtime, device_manager, event_bus,
            audio_combiner, save_callback=save_callback, settings=settings)

    def run(self, poll_interval=None):
        if poll_interval is None:
            poll_interval = self._poll_interval
        # Explicit per-call overrides remain supported, validated before UI work.
        import math
        import threading
        if (isinstance(poll_interval, bool) or not isinstance(poll_interval, (int, float))
                or not 0 < poll_interval <= threading.TIMEOUT_MAX or not math.isfinite(poll_interval)):
            raise ValueError('GTK.UI_POLL_INTERVAL override requires finite positive platform-sized seconds')
        if not HAS_GTK:
            self._manager.logger.error("GTK not available")
            return
        self._manager.open_ui()
        import time
        while self._manager.is_open():
            time.sleep(poll_interval)

    def stop(self):
        self._manager.close_ui()

    def update_device_list(self):
        self._manager.update_device_list()
