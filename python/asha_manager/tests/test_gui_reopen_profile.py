"""Shared reopen signal contract; never install handlers or send real signals."""
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, patch
import signal
import pytest
from asha_manager.config.settings import GuiReopenSettings
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.core import lock as lock_module
from asha_manager.app import application
from test_configuration_rewiring import config, bootstrap_settings
from test_application_runtime_settings import make as make_app
from test_lock_persistence_profile import make as make_lock
from test_no_device_startup import invoke
from test_configuration_rewiring import force_fields

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True): yield

@pytest.mark.parametrize('name', ['SIGUSR1', 'SIGUSR2', 'sigusr2', ''])
def test_sender_receiver_use_same_cached_signal_and_real_handlers(name):
    data = {'LOCK': {'GUI_REOPEN_SIGNAL': name}}
    cfg, settings, owner = make_lock(data)
    cfg_app, app, _ = make_app(data)
    expected = signal.SIGUSR2 if name.upper() == 'SIGUSR2' else signal.SIGUSR1
    force_fields(settings, gui_reopen_signal='SIGKILL')
    cfg_app._loader._file_data['LOCK']['GUI_REOPEN_SIGNAL'] = 'SIGTERM'
    owner._read_old_state = Mock(return_value={'pid': 12345})
    app.gtk_manager = Mock()
    with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late read')):
        with patch.object(lock_module.os, 'kill') as kill:
            assert owner.request_gui_reopen()
            kill.assert_called_once_with(12345, expected)
        with patch.object(application.signal, 'signal') as register:
            app._setup_signal_handlers()
    handlers = {call.args[0]: call.args[1] for call in register.call_args_list}
    assert len(handlers) == len(register.call_args_list)
    handlers[expected](expected, None)
    app.gtk_manager.open_ui.assert_called_once()
    assert not app.runtime.shutdown_event.is_set()
    handlers[signal.SIGTERM](signal.SIGTERM, None)
    assert app.runtime.shutdown_event.is_set() and app._shutdown_requested

@pytest.mark.parametrize('held,pid', [(True, 12), (False, None)])
def test_sender_guards_preserved(held, pid):
    _, _, owner = make_lock({'LOCK': {'GUI_REOPEN_SIGNAL': 'SIGUSR2'}})
    owner._held = held; owner._read_old_state = Mock(return_value={'pid': pid})
    with patch.object(lock_module.os, 'kill') as kill:
        assert not owner.request_gui_reopen()
    kill.assert_not_called()


def test_signal_failure_not_retried_and_absent_gui_is_noop():
    _, _, owner = make_lock({'LOCK': {'GUI_REOPEN_SIGNAL': 'SIGUSR2'}})
    owner._read_old_state = Mock(return_value={'pid': 12})
    with patch.object(lock_module.os, 'kill', side_effect=ProcessLookupError) as kill:
        assert not owner.request_gui_reopen()
    assert kill.call_count == 1
    _, app, _ = make_app({'LOCK': {'GUI_REOPEN_SIGNAL': 'SIGUSR2'}})
    app.gtk_manager = None
    with patch.object(application.signal, 'signal') as register: app._setup_signal_handlers()
    handler = next(c.args[1] for c in register.call_args_list if c.args[0] == signal.SIGUSR2)
    handler(signal.SIGUSR2, None)
    assert not app.runtime.shutdown_event.is_set()

@pytest.mark.parametrize('bad', ['SIGTERM', 'SIGINT', 'SIGHUP', 'SIGKILL', 'SIGSTOP', 'SIGCHLD', 'SIGWINCH', 'UNKNOWN', 'SIGUSR1\0'])
def test_bad_source_rejected_before_bootstrap_side_effects(tmp_path, bad, capsys):
    cfg = config({'LOCK': {'GUI_REOPEN_SIGNAL': bad}})
    assert any('LOCK.GUI_REOPEN_SIGNAL' in e for e in ConfigValidator.validate(cfg, CONFIG_SCHEMA))
    assert invoke(tmp_path, {'LOCK': {'GUI_REOPEN_SIGNAL': bad}, 'APP': {'PRIMARY_DEVICES': ['Aid']}}) != 0
    assert 'LOCK.GUI_REOPEN_SIGNAL' in capsys.readouterr().err

@pytest.mark.parametrize('bad', [None, True, 12, 'SIGTERM', 'unknown'])
def test_bad_direct_lock_profile_before_resources(bad):
    settings = bootstrap_settings('lock_settings', config())
    force_fields(settings, gui_reopen_signal=bad)
    with patch.object(lock_module.threading, 'RLock') as mutex, patch.object(lock_module.atexit, 'register') as register:
        with pytest.raises(ValueError): lock_module.ProcessLockManager('/mock/lock', '/mock/state', settings, Mock())
    mutex.assert_not_called(); register.assert_not_called()


def test_unavailable_signal_rejected_without_lookup_fallback():
    with patch.dict(signal.__dict__):
        del signal.SIGUSR2
        with pytest.raises(ValueError): GuiReopenSettings('SIGUSR2')


def test_precedence_overlay_immutability_and_session_restart():
    cfg = config({'LOCK': {'GUI_REOPEN_SIGNAL': 'SIGUSR1'}}, ['--lock-gui-reopen-signal=SIGUSR2'])
    with patch.dict('os.environ', {'ASHA_LOCK_GUI_REOPEN_SIGNAL': 'SIGUSR1'}):
        old = GuiReopenSettings.from_config(cfg)
    assert old.signal_number == signal.SIGUSR1
    assert GuiReopenSettings.from_config(cfg).signal_number == signal.SIGUSR2
    overlay = SessionConfig(cfg); overlay.set('LOCK.GUI_REOPEN_SIGNAL', 'SIGUSR1')
    assert GuiReopenSettings.from_config(overlay) == old
    assert GuiReopenSettings.capture(SimpleNamespace()) == GuiReopenSettings()
    with pytest.raises(FrozenInstanceError): old.signal_number = signal.SIGTERM
    assert ConfigChangeHandler(Mock(), Mock(), Mock()).classify('LOCK.GUI_REOPEN_SIGNAL') == 'session_restart'

