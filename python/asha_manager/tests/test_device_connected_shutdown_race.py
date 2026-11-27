"""#1a: a late DeviceConnected during terminal shutdown is a shutdown race.

``BluetoothManager.stop()`` shuts the audio-start executor down on full
shutdown.  A ``DeviceConnected`` published after that used to make
``_on_device_connected``'s ``submit()`` raise ``RuntimeError: cannot
schedule new futures after shutdown``; EventBus caught it and logged a
misleading "Error handling event DeviceConnected" traceback.  Now, when the
runtime shutdown event is set, the race is logged at DEBUG and ignored;
any other submit failure propagates exactly as before.

Real BluetoothManager handler, real EventBus, real ThreadPoolExecutor.
"""
from concurrent.futures import ThreadPoolExecutor
from types import SimpleNamespace
from unittest.mock import Mock

from asha_manager.bluetooth.manager import BluetoothManager
from asha_manager.core.event_bus import EventBus
from asha_manager.core.events import DeviceConnected
from asha_manager.core.state import RuntimeState

MAC = "0A:0B:0C:0D:0E:10"


def _manager(shutting_down):
    mgr = BluetoothManager.__new__(BluetoothManager)
    mgr.logger = Mock()
    mgr.runtime = RuntimeState()
    if shutting_down:
        mgr.runtime.shutdown_event.set()
    executor = ThreadPoolExecutor(max_workers=1)
    executor.shutdown(wait=True)  # what stop() does on full shutdown
    mgr._audio_start_executor = executor
    mgr.connect_context = SimpleNamespace(mode_override=None)
    mgr.device_manager = Mock()
    mgr._reset_latency_on_connect = False
    bus_logger = Mock()
    bus = EventBus(bus_logger)
    bus.subscribe("DeviceConnected", mgr._on_device_connected)
    return mgr, bus, bus_logger


def test_late_device_connected_during_shutdown_has_no_traceback():
    mgr, bus, bus_logger = _manager(shutting_down=True)
    bus.publish(DeviceConnected(mac=MAC))
    bus_logger.exception.assert_not_called()
    mgr.logger.debug.assert_any_call(
        "DeviceConnected %s during shutdown: audio-start executor "
        "already shut down; ignored", MAC)


def test_submit_failure_outside_shutdown_is_still_reported():
    _mgr, bus, bus_logger = _manager(shutting_down=False)
    bus.publish(DeviceConnected(mac=MAC))
    bus_logger.exception.assert_called_once_with("Error handling event DeviceConnected")


def test_normal_device_connected_still_submits_audio_start():
    mgr, bus, bus_logger = _manager(shutting_down=False)
    mgr._audio_start_executor = Mock()
    bus.publish(DeviceConnected(mac=MAC))
    mgr._audio_start_executor.submit.assert_called_once_with(mgr._maybe_start_audio)
    bus_logger.exception.assert_not_called()

