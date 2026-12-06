"""Native GTK4 resize regression; run under xvfb-run with GI on PYTHONPATH.
No Bluetooth backend, child sink, or configuration persistence is started.
"""
import sys
from pathlib import Path
from unittest.mock import Mock

sys.path.insert(0, str(Path(__file__).resolve().parents[3]))
from asha_manager.gui.gtk_manager import GtkUIManager, Gtk, GLib
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver
from asha_manager.config.session_config import SessionConfig
from asha_manager.core.event_bus import EventBus
from asha_manager.core.state import RuntimeState


def main():
    config = SessionConfig(ConfigResolver(ConfigLoader({}, file_data={
        'GTK': {'WINDOW_WIDTH': 360}, 'GATT': {'VOLUME_VALUE': '0xE0'},
    }), DEFAULTS))
    runtime = RuntimeState()
    runtime.set_latencies(34, 0)
    devices = Mock()
    devices.list_connected.return_value = []
    ui = GtkUIManager(config, Mock(), runtime, devices, EventBus(), Mock(),
                      show_latency_controls='--combiner' in sys.argv,
                      gatt_readiness=lambda: 'Ready')
    app = Gtk.Application(application_id='com.asha.layouttest')
    ui._gtk_app = app
    failures = []
    observations = []
    widths = iter((360, 420, 800, 360))

    def finish():
        if ui._window is not None:
            ui._window.close()
        app.quit()

    def resize():
        try:
            width = next(widths)
        except StopIteration:
            try:
                assert observations[1][1] > observations[0][1], observations
                assert observations[2][1] > observations[1][1], observations
                assert observations[3][1] == observations[0][1], observations
                assert len({item[2] for item in observations}) == 1, observations
            except BaseException as exc:
                failures.append(exc)
            finish()
            return
        ui._window.set_default_size(width, 300)
        GLib.timeout_add(200, check, width)

    def check(requested_width):
        try:
            entry = ui._gatt_volume_entry
            row = entry.get_parent()
            container = row.get_parent()
            button = entry.get_next_sibling()
            actual = row.get_width()
            assert abs(actual - min(container.get_width(), 480)) <= 1, (
                requested_width, container.get_width(), actual)
            found, bounds = row.compute_bounds(container)
            assert found
            left = bounds.get_x()
            assert abs(2 * left + actual - container.get_width()) <= 2
            assert entry.get_hexpand()
            assert entry.get_text() == '0xE0'
            assert entry.get_max_length() == DEFAULTS['GTK']['GATT_VOLUME_ENTRY_MAX_LEN']
            assert button.get_label() == 'Trigger GATT'
            observations.append((actual, entry.get_width(), button.get_width()))
            print('resize', requested_width, 'container', container.get_width(),
                  'row/input/button', observations[-1], 'left', left)
        except BaseException as exc:
            failures.append(exc)
            finish()
            return GLib.SOURCE_REMOVE
        resize()
        return GLib.SOURCE_REMOVE

    def activate(application):
        ui._create_window()
        resize()

    def watchdog():
        failures.append(AssertionError('Native layout test timed out'))
        finish()
        return GLib.SOURCE_REMOVE

    app.connect('activate', activate)
    watchdog_id = GLib.timeout_add_seconds(10, watchdog)
    app.run([])
    GLib.source_remove(watchdog_id)
    if failures:
        raise failures[0]
    assert len(observations) == 4, observations
    print('PASS: centered responsive GATT row capped at 480 logical pixels')


if __name__ == '__main__':
    main()

