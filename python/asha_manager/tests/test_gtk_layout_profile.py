"""Layout settings reach actual widget construction using mocked GTK, no UI loop."""
from dataclasses import FrozenInstanceError, fields
from types import SimpleNamespace
from unittest.mock import Mock, patch, call
import pytest
from asha_manager.gui import gtk_manager as module
from asha_manager.config.settings import GtkSettings
from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.core.state import RuntimeState
from asha_manager.core.event_bus import EventBus
from test_configuration_rewiring import config

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True): yield


def build(cfg, gtk, show=True, settings=None):
    devices = Mock(); devices.list_connected.return_value = []
    runtime = RuntimeState(); runtime.set_latencies(34, 0)
    ui = module.GtkUIManager(cfg, Mock(), runtime, devices, EventBus(), Mock(),
                             settings=settings, show_latency_controls=show)
    ui._gtk_app = Mock()
    # Prefilling volume is a separate existing config consumer, outside layout.
    ui._initialize_gatt_config_value = Mock()
    return ui

@pytest.mark.parametrize('show', [False, True])
def test_nine_nondefault_layout_controls_reach_real_widget_calls_and_cache(show):
    values = {'WINDOW_TITLE': 'Custom control', 'WINDOW_WIDTH': 720, 'WINDOW_HEIGHT': 360,
              'MARGIN': 0, 'LAYOUT_SPACING': 7, 'LATENCY_MIN': 20, 'LATENCY_MAX': 300,
              'LATENCY_STEP': 5, 'GATT_VOLUME_ENTRY_MAX_LEN': 14}
    cfg = config({'GTK': values.copy()})
    gtk = Mock(); gtk.Orientation.VERTICAL = 1; gtk.Orientation.HORIZONTAL = 2
    with patch.object(module, 'Gtk', gtk, create=True), patch.object(module, 'GLib', Mock(), create=True):
        ui = build(cfg, gtk, show)
        cfg._loader._file_data['GTK'].update({key: 'mutated' for key in values})
        ui._create_window()
    window = gtk.ApplicationWindow.return_value
    window.set_title.assert_called_once_with('Custom control')
    window.set_default_size.assert_called_once_with(720, 360)
    for side in ('top', 'bottom', 'start', 'end'):
        getattr(gtk.Box.return_value, 'set_margin_'+side).assert_called_once_with(0)
    assert all(c.kwargs['spacing'] == 7 for c in gtk.Box.call_args_list if 'spacing' in c.kwargs)
    assert gtk.SpinButton.new_with_range.call_args_list == ([call(20,300,5)] * 2 if show else [])
    gtk.Entry.return_value.set_max_length.assert_called_once_with(14)
    with pytest.raises(FrozenInstanceError): ui.settings.window_width = 999

@pytest.mark.parametrize('width,height', [(-1,-1),(0,0),(200,100)])
def test_supported_size_hints_remain_exact(width,height):
    cfg = config({'GTK': {'WINDOW_WIDTH': width, 'WINDOW_HEIGHT': height}})
    gtk = Mock()
    with patch.object(module, 'Gtk', gtk, create=True), patch.object(module, 'GLib', Mock(), create=True):
        ui = build(cfg, gtk); ui._create_window()
    gtk.ApplicationWindow.return_value.set_default_size.assert_called_once_with(width,height)

@pytest.mark.parametrize('field,bad', [
    ('window_width', -2), ('window_height', 2**31), ('margin', -1),
    ('latency_min', -1), ('latency_max', 501), ('latency_step', 0),
    ('layout_spacing', -1), ('gatt_volume_entry_max_len', 0),
    ('window_title', None), ('window_title', 'bad\0title'), ('window_title', '\ud800'),
    *[(name, True) for name in GtkSettings.LAYOUT_DOMAINS],
    *[(name, 1.5) for name in GtkSettings.LAYOUT_DOMAINS],
])
def test_invalid_direct_layout_before_events(field,bad):
    cfg = config(); base = GtkSettings.from_config(cfg)
    settings = SimpleNamespace(**{f.name:getattr(base,f.name) for f in fields(base)})
    setattr(settings, field, bad)
    with patch.object(module.threading, 'Event') as event:
        with pytest.raises(ValueError):
            module.GtkUIManager(cfg, Mock(), Mock(), Mock(), Mock(), Mock(), settings=settings)
    event.assert_not_called()

@pytest.mark.parametrize('key,bad', [('WINDOW_WIDTH', 2.5), ('WINDOW_HEIGHT', -2), ('MARGIN', -1),
    ('LATENCY_STEP', 0), ('GATT_VOLUME_ENTRY_MAX_LEN', 129), ('WINDOW_TITLE', 'bad\0title')])
def test_source_domains_preflight_and_direct_resolution(key,bad):
    cfg = config({'GTK': {key:bad}})
    assert any('GTK.'+key in e for e in ConfigValidator.validate(cfg, CONFIG_SCHEMA))
    with pytest.raises(ValueError): GtkSettings.from_config(cfg)


def test_bounds_order_rejected_and_degenerate_range_retained():
    cfg = config({'GTK': {'LATENCY_MIN': 100, 'LATENCY_MAX': 50}})
    assert any('LATENCY_MIN' in e for e in ConfigValidator.validate(cfg, CONFIG_SCHEMA))
    with pytest.raises(ValueError): GtkSettings.from_config(cfg)
    equal = GtkSettings.from_config(config({'GTK': {'LATENCY_MIN': 50, 'LATENCY_MAX': 50}}))
    assert equal.latency_min == equal.latency_max == 50


def test_precedence_overlay_and_restart_contract():
    cfg = config({'GTK': {'WINDOW_WIDTH': 400}}, ['--gtk-window-width=500'])
    with patch.dict('os.environ', {'ASHA_GTK_WINDOW_WIDTH':'600'}): old = GtkSettings.from_config(cfg)
    assert old.window_width == 600
    assert GtkSettings.from_config(cfg).window_width == 500
    overlay = SessionConfig(cfg); overlay.set('GTK.WINDOW_WIDTH', 700)
    assert GtkSettings.from_config(overlay).window_width == 700
    assert old.window_width == 600
    handler = ConfigChangeHandler(Mock(), Mock(), Mock())
    for name in [*GtkSettings.LAYOUT_DOMAINS, 'window_title']:
        assert handler.classify('GTK.'+name.upper()) == 'session_restart'


def test_latency_step_source_keeps_established_fractional_truncation():
    cfg = config({'GTK': {'LATENCY_STEP': 2.9}})
    assert ConfigValidator.validate(cfg, CONFIG_SCHEMA) == []
    assert GtkSettings.from_config(cfg).latency_step == 2

