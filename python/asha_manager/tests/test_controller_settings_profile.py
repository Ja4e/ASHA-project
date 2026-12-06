"""Controller configuration consumer tests; no native radio or bus operations."""
from dataclasses import FrozenInstanceError, fields
from types import SimpleNamespace
from unittest.mock import Mock, patch
import pytest
from asha_manager.config.settings import ControllerSettings
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.bluetooth.controller import ControllerRecovery, GnomeControllerTransport
from test_controller_recovery import config, FakeRadio
from test_bluetooth_startup import Clock

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield

@pytest.mark.parametrize('key,bad', [
    ('FAILURE_THRESHOLD', True), ('FAILURE_THRESHOLD', 'nan'), ('FAILURE_THRESHOLD', 100001),
    ('MAX_RESTARTS', False), ('MAX_RESTARTS', 'nan'), ('MAX_RESTARTS', -1),
    ('COMMAND_TIMEOUT', True), ('COMMAND_TIMEOUT', 'nan'), ('STATE_TIMEOUT', 'inf'),
    ('POLL_INTERVAL', 0), ('GDBUS_COMMAND', []), ('BUSCTL_COMMAND', ['']),
    ('GDBUS_COMMAND', ['bad\0command']), ('BUSCTL_COMMAND', [12]),
])
def test_invalid_configuration_before_transport_resources(key, bad):
    cfg = config({'CONTROLLER': {key: bad}})
    assert any('CONTROLLER.' + key in error for error in ConfigValidator.validate(cfg, CONFIG_SCHEMA))
    with patch('asha_manager.bluetooth.controller.threading.Event') as event:
        with pytest.raises(ValueError):
            GnomeControllerTransport(cfg, ControllerSettings.from_config(cfg), runner=Mock())
        event.assert_not_called()

@pytest.mark.parametrize('field,bad', [('off_on_exit', 1), ('restart_enabled', 'true'),
    ('failure_threshold', 1.2), ('max_restarts', True), ('command_timeout', 0),
    ('state_timeout', float('nan')), ('poll_interval', False), ('gdbus_command', [])])
def test_direct_capture_before_lock(field, bad):
    with patch('asha_manager.bluetooth.controller.threading.Lock') as lock:
        with pytest.raises(ValueError):
            ControllerRecovery(SimpleNamespace(**{field: bad}), Mock(), Mock(), Mock(), Mock())
        lock.assert_not_called()


def test_nondefault_command_consumers_are_isolated_from_source_mutation():
    data = {'CONTROLLER': {'GDBUS_COMMAND': ['custom-gdbus', '--flag'],
                          'BUSCTL_COMMAND': ['custom-busctl'], 'COMMAND_TIMEOUT': .7}}
    cfg = config(data)
    settings = ControllerSettings.from_config(cfg)
    run = Mock(return_value=SimpleNamespace(stdout='{"type":"b","data":true}'))
    owner = GnomeControllerTransport(cfg, settings, runner=run)
    data['CONTROLLER']['GDBUS_COMMAND'][0] = 'changed'
    data['CONTROLLER']['BUSCTL_COMMAND'].append('changed')
    with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late config read')):
        owner._set_blocked(FakeRadio(), True)
        assert run.call_args.args[0][:2] == ['custom-gdbus', '--flag']
        assert run.call_args.kwargs['timeout'] == .7
        assert owner._json('--system', ['example'], 'b') is True
        assert run.call_args.args[0][:2] == ['custom-busctl', '--system']
    assert settings.gdbus_command == ('custom-gdbus', '--flag')
    with pytest.raises(FrozenInstanceError):
        settings.command_timeout = 4


def test_state_poll_and_command_deadlines_reach_consumers():
    cfg = config({'CONTROLLER': {'STATE_TIMEOUT': .23, 'POLL_INTERVAL': .1,
                                'COMMAND_TIMEOUT': .7}})
    run = Mock(return_value=SimpleNamespace(stdout=''))
    owner = GnomeControllerTransport(cfg, ControllerSettings.from_config(cfg), runner=run)
    clock = Clock()
    owner._waiter = Mock()
    owner._waiter.wait.side_effect = clock.sleep
    with patch('asha_manager.bluetooth.controller.time.monotonic', side_effect=clock.now):
        owner._run(['safe-mocked-command'], deadline=.12)
        assert run.call_args.kwargs['timeout'] == .12
        with pytest.raises(TimeoutError):
            owner._wait(lambda deadline: False)
        assert [c.args[0] for c in owner._waiter.wait.call_args_list] == pytest.approx([.1, .1, .03])
        radio = Mock()
        radio.wait_for.return_value = []
        owner._confirm_radio(radio, True)
        assert radio.wait_for.call_args.args[:3] == (True, .46, .1)

@pytest.mark.parametrize('enabled', [False, True])
def test_recovery_switch_threshold_limit_and_exit_snapshot(enabled):
    cfg = config({'CONTROLLER': {'RESTART_ENABLED': enabled, 'OFF_ON_EXIT': True,
                                'FAILURE_THRESHOLD': 2, 'MAX_RESTARTS': 1}})
    settings = ControllerSettings.from_config(cfg)
    transport = Mock(); transport.primary_connected.return_value = False
    dm = Mock(); dm.primary_count.return_value = 0
    stop = Mock(); stop.is_set.return_value = False
    owner = ControllerRecovery(settings, transport, dm, stop, Mock())
    cfg._loader._file_data['CONTROLLER'].update(RESTART_ENABLED=False, FAILURE_THRESHOLD=9, OFF_ON_EXIT=False)
    with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late config read')):
        owner.result('primary', False); assert not owner.poll()
        owner.result('primary', False); assert owner.poll() is enabled
        for _ in range(5): owner.result('primary', False)
        assert not owner.poll()
        owner.shutdown(); owner.shutdown()
    assert transport.restart.call_count == int(enabled)
    transport.off.assert_called_once()


def test_precedence_overlay_and_reconstruction_contract():
    cfg = config({'CONTROLLER': {'FAILURE_THRESHOLD': 5}})
    with patch.dict('os.environ', {'ASHA_CONTROLLER_FAILURE_THRESHOLD': '2'}):
        old = ControllerSettings.from_config(cfg)
    overlay = SessionConfig(cfg); overlay.set('CONTROLLER.FAILURE_THRESHOLD', 4)
    assert ControllerSettings.from_config(overlay).failure_threshold == 4
    assert old.failure_threshold == 2
    handler = ConfigChangeHandler(Mock(), Mock(), Mock())
    for item in fields(ControllerSettings):
        assert handler.classify('CONTROLLER.' + item.name.upper()) == 'session_restart'


def test_registered_count_coercion_preserves_historical_truncation():
    cfg = config({'CONTROLLER': {'FAILURE_THRESHOLD': 3.9, 'MAX_RESTARTS': 2.9}})
    assert ConfigValidator.validate(cfg, CONFIG_SCHEMA) == []
    settings = ControllerSettings.from_config(cfg)
    assert settings.failure_threshold == 3 and settings.max_restarts == 2

