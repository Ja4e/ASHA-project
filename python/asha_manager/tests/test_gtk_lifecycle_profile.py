"""Cached GTK waits and restart policy with fake clocks/events, never native GTK."""
from dataclasses import fields
from types import SimpleNamespace
from unittest.mock import Mock, patch
import pytest
from asha_manager.gui import gtk_manager as gm, gtk_ui as shim
from asha_manager.config.settings import GtkSettings
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from test_configuration_rewiring import config
from test_gtk_layout_profile import build
from test_bluetooth_startup import Clock

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True): yield


def make(values):
    cfg = config({'GTK': values})
    owner = build(cfg, Mock())
    cfg._loader._file_data['GTK'].update({key: 99 for key in values})
    return owner


def test_window_wait_deadline_and_slice_at_actual_event():
    owner = make({'WIDGET_CREATE_TIMEOUT': .23, 'WINDOW_READY_POLL_SLICE': .1})
    owner._gtk_thread = Mock(); owner._gtk_thread.is_alive.return_value = True
    owner._window_ready = Mock(); clock = Clock()
    def wait(timeout): clock.sleep(timeout); return False
    owner._window_ready.wait.side_effect = wait
    with patch.object(gm, 'HAS_GTK', True), patch.object(gm, 'GLib', Mock(), create=True), patch.object(gm.time, 'monotonic', side_effect=clock.now):
        assert not owner.open_ui()
    assert [c.kwargs['timeout'] for c in owner._window_ready.wait.call_args_list] == pytest.approx([.1,.1,.03])


def test_restart_close_budget_and_poll_sleep_preserved():
    owner = make({'RESTART_CLOSE_TIMEOUT': .13, 'WIDGET_POLL_INTERVAL': .05})
    owner.close_ui = Mock(); owner.is_open = Mock(return_value=True); owner.open_ui = Mock(return_value=True)
    clock = Clock()
    with patch.object(gm, 'HAS_GTK', True), patch.object(gm.time, 'monotonic', side_effect=clock.now), patch.object(gm.time, 'sleep', side_effect=clock.sleep) as sleep:
        assert owner.restart_ui()
    assert [c.args[0] for c in sleep.call_args_list] == [.05]*3
    assert clock.t == pytest.approx(.15)  # Existing final-sleep overrun is not changed.
    owner.open_ui.assert_called_once(); assert not owner._restarting

@pytest.mark.parametrize('timeout', [0,.27])
def test_destroy_join_uses_cached_budget(timeout):
    owner = make({'THREAD_JOIN_TIMEOUT': timeout})
    worker = Mock(); owner._gtk_thread = worker; owner.close_ui = Mock()
    with patch.object(gm, 'HAS_GTK', True), patch.object(gm, 'GLib', Mock(), create=True): owner.destroy()
    worker.join.assert_called_once_with(timeout=timeout)
    assert owner._stop_requested and owner._gtk_thread is None

@pytest.mark.parametrize('keep', [False,True])
def test_restart_event_gate_uses_cached_boolean_and_only_closes(keep):
    owner = make({'KEEP_ON_RECONNECT': keep}); window = Mock(); owner._window = window
    owner.open_ui = Mock()
    with patch.object(gm, 'GLib', Mock(), create=True) as glib:
        owner._on_asha_restart(None)
        assert glib.idle_add.call_count == int(not keep)
        if not keep: glib.idle_add.call_args.args[0]()
    assert window.close.call_count == int(not keep)
    owner.open_ui.assert_not_called()

@pytest.mark.parametrize('override,expected', [(None,.07),(.03,.03)])
def test_compatibility_wrapper_caches_poll_and_supports_explicit_override(override,expected):
    cfg = config({'GTK': {'UI_POLL_INTERVAL': .07}})
    with patch.object(shim, 'GtkUIManager') as factory, patch.object(shim, 'HAS_GTK', True):
        owner = shim.GtkUI(cfg,Mock(),Mock(),Mock(),Mock(),Mock())
        cfg._loader._file_data['GTK']['UI_POLL_INTERVAL'] = 99
        factory.return_value.is_open.side_effect = [True,False]
        with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late read')), patch('time.sleep') as sleep:
            owner.run(override)
        sleep.assert_called_once_with(expected)
        factory.return_value.open_ui.assert_called_once()

@pytest.mark.parametrize('bad', [0,-1,True,float('nan')])
def test_invalid_wrapper_override_before_open(bad):
    with patch.object(shim, 'GtkUIManager') as factory:
        owner = shim.GtkUI(config(),Mock(),Mock(),Mock(),Mock(),Mock())
        with pytest.raises(ValueError): owner.run(bad)
    factory.return_value.open_ui.assert_not_called()

@pytest.mark.parametrize('name', sorted(GtkSettings.TIMING_FIELDS))
@pytest.mark.parametrize('bad', [True,-1,float('inf')])
def test_invalid_direct_timings_before_events(name,bad):
    cfg = config(); base = GtkSettings.from_config(cfg)
    settings = SimpleNamespace(**{f.name:getattr(base,f.name) for f in fields(base)})
    setattr(settings,name,bad)
    with patch.object(gm.threading, 'Event') as event:
        with pytest.raises(ValueError): gm.GtkUIManager(cfg,Mock(),Mock(),Mock(),Mock(),Mock(),settings=settings)
    event.assert_not_called()

@pytest.mark.parametrize('name', sorted(GtkSettings.POSITIVE_TIMINGS))
def test_positive_poll_domains_preflight(name):
    cfg = config({'GTK': {name.upper(): 0}})
    assert any('GTK.'+name.upper() in e for e in ConfigValidator.validate(cfg,CONFIG_SCHEMA))
    with pytest.raises(ValueError): GtkSettings.from_config(cfg)


def test_keep_boolean_direct_and_classification():
    cfg = config(); base = GtkSettings.from_config(cfg)
    values = {f.name:getattr(base,f.name) for f in fields(base)}
    with pytest.raises(ValueError): GtkSettings(**dict(values,keep_on_reconnect=1))
    handler = ConfigChangeHandler(Mock(),Mock(),Mock())
    for name in [*GtkSettings.TIMING_FIELDS,'keep_on_reconnect']:
        assert handler.classify('GTK.'+name.upper()) == 'session_restart'

