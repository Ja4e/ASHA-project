"""ENV.PREFIX bootstrap and actual cached consumers; no hardware/application launch."""
import json
from dataclasses import FrozenInstanceError
from unittest.mock import Mock, mock_open, patch

import pytest

from asha_manager.cli import build_cli_parser
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.settings import ConnectionDelaySettings
from test_configuration_rewiring import bootstrap_settings


@pytest.fixture(autouse=True)
def isolated_environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def resolver(data=None, argv=(), **loader_options):
    return ConfigResolver(ConfigLoader(vars(build_cli_parser().parse_args(argv)),
                                      file_data=data or {}, **loader_options), DEFAULTS)


@pytest.mark.parametrize('file_prefix,cli_prefix,env_prefix,expected', [
    (None, None, None, 'ASHA_'), ('FILE_', None, None, 'FILE_'),
    ('FILE_', 'CLI_', None, 'CLI_'), ('FILE_', 'CLI_', 'ENV_', 'ENV_'),
    ('FILE_', '', None, ''), ('FILE_', 'CLI_', '', ''),
])
def test_namespace_precedence_reaches_actual_environment_lookup(monkeypatch, file_prefix, cli_prefix, env_prefix, expected):
    data = {'GTK': {'WINDOW_WIDTH': 201}}
    if file_prefix is not None:
        data['ENV'] = {'PREFIX': file_prefix}
    argv = ['--gtk-window-width', '302']
    if cli_prefix is not None:
        argv += ['--env-prefix', cli_prefix]
    if env_prefix is not None:
        monkeypatch.setenv('ASHA_ENV_PREFIX', env_prefix)
    monkeypatch.setenv(expected + 'GTK_WINDOW_WIDTH', '403')
    cfg = resolver(data, argv)
    assert cfg.get('ENV.PREFIX', str) == expected
    assert bootstrap_settings('gtk_settings', cfg).window_width == 403
    monkeypatch.delenv(expected + 'GTK_WINDOW_WIDTH')
    assert bootstrap_settings('gtk_settings', cfg).window_width == 302
    file_only = resolver(data, ['--env-prefix', expected])
    assert file_only.get('GTK.WINDOW_WIDTH', int) == 201


def test_namespace_bootstrap_anchor_cannot_recursively_rename_itself(monkeypatch):
    monkeypatch.setenv('ASHA_ENV_PREFIX', 'ONE_')
    monkeypatch.setenv('ONE_ENV_PREFIX', 'TWO_')
    monkeypatch.setenv('TWO_ENV_PREFIX', 'THREE_')
    monkeypatch.setenv('ONE_GTK_WINDOW_WIDTH', '611')
    monkeypatch.setenv('TWO_GTK_WINDOW_WIDTH', '722')
    cfg = resolver({'ENV': {'PREFIX': 'FILE_'}})
    assert cfg.get('ENV.PREFIX', str) == 'ONE_'
    assert cfg.get('GTK.WINDOW_WIDTH', int) == 611


def test_old_namespace_is_not_an_implicit_environment_fallback(monkeypatch):
    monkeypatch.setenv('ASHA_GTK_WINDOW_WIDTH', '999')
    cfg = resolver({'ENV': {'PREFIX': 'NEW_'}, 'GTK': {'WINDOW_WIDTH': 345}})
    assert cfg.get('GTK.WINDOW_WIDTH', int) == 345
    monkeypatch.setenv('NEW_GTK_WINDOW_WIDTH', '567')
    assert cfg.get('GTK.WINDOW_WIDTH', int) == 567


def test_direct_construction_prefix_is_a_fallback_not_a_second_precedence_system(monkeypatch):
    monkeypatch.setenv('DIRECT_GTK_WINDOW_WIDTH', '401')
    cfg = resolver(env_prefix='DIRECT_')
    assert cfg.get('ENV.PREFIX', str) == 'DIRECT_'
    assert cfg.get('GTK.WINDOW_WIDTH', int) == 401
    cfg = resolver({'ENV': {'PREFIX': 'FILE_'}}, env_prefix='DIRECT_')
    assert cfg.get('ENV.PREFIX', str) == 'FILE_'
    cfg = resolver({'ENV': {'PREFIX': 'FILE_'}}, ['--env-prefix', 'CLI_'], env_prefix='DIRECT_')
    assert cfg.get('ENV.PREFIX', str) == 'CLI_'
    monkeypatch.setenv('ASHA_ENV_PREFIX', 'ENV_')
    assert resolver({'ENV': {'PREFIX': 'FILE_'}}, ['--env-prefix', 'CLI_'], env_prefix='DIRECT_').get('ENV.PREFIX', str) == 'ENV_'


def test_frozen_namespace_survives_source_mutation_but_new_loader_reconstructs(monkeypatch):
    data = {'ENV': {'PREFIX': 'FILE_'}}
    args = vars(build_cli_parser().parse_args(['--env-prefix', 'CLI_']))
    monkeypatch.setenv('ASHA_ENV_PREFIX', 'OLD_')
    monkeypatch.setenv('OLD_GTK_WINDOW_WIDTH', '411')
    monkeypatch.setenv('NEW_GTK_WINDOW_WIDTH', '522')
    loader = ConfigLoader(args, file_data=data); cfg = ConfigResolver(loader, DEFAULTS)
    namespace = loader._namespace
    monkeypatch.setenv('ASHA_ENV_PREFIX', 'NEW_')
    args['env_prefix'] = 'MUTATED_'; data['ENV']['PREFIX'] = 'MUTATED_FILE_'
    assert loader._namespace is namespace
    assert cfg.get('ENV.PREFIX', str) == 'OLD_'
    assert cfg.get('GTK.WINDOW_WIDTH', int) == 411
    with pytest.raises(FrozenInstanceError):
        namespace.prefix = 'CHANGED_'
    fresh = ConfigResolver(ConfigLoader(args, file_data=data), DEFAULTS)
    assert fresh.get('GTK.WINDOW_WIDTH', int) == 522


@pytest.mark.parametrize('prefix', ['', 'CUSTOM_', 'unicode_ä_', 'with-dash_'])
def test_literal_namespace_is_not_limited_to_shell_identifier_syntax(monkeypatch, prefix):
    monkeypatch.setenv(prefix + 'GTK_WINDOW_WIDTH', '456')
    cfg = resolver({'ENV': {'PREFIX': prefix}})
    assert cfg.get('GTK.WINDOW_WIDTH', int) == 456
    assert not any('ENV.PREFIX' in error for error in ConfigValidator.validate(cfg, CONFIG_SCHEMA))


@pytest.mark.parametrize('value', [1, False, [], {}, 'bad=prefix', 'bad\x00prefix', 'random:A-B', 'static:P_'])
def test_invalid_prefix_rejected_at_loader_construction(value):
    with pytest.raises(ValueError, match='ENV.PREFIX'):
        resolver({'ENV': {'PREFIX': value}})


@pytest.mark.parametrize('value', ['bad=prefix', 'bad\x00prefix', 7, ['P_']])
def test_invalid_pending_overlay_is_also_reported_by_validator(value):
    cfg = SessionConfig(resolver())
    cfg.set('ENV.PREFIX', value)
    assert any('ENV.PREFIX' in error for error in ConfigValidator.validate(cfg, CONFIG_SCHEMA))


def test_seconds_and_trace_explicit_names_remain_absolute(monkeypatch):
    monkeypatch.setenv('NS_ENV_DELAY_SECONDS_KEY', 'MY_DELAY')
    monkeypatch.setenv('MY_DELAY', '7')
    monkeypatch.setenv('NS_DELAY_CONNECTION_SECONDS', '9')
    monkeypatch.setenv('NS_DBUS_TRACE', 'false')
    monkeypatch.setenv('MY_TRACE', 'true')
    cfg = resolver({'ENV': {'PREFIX': 'NS_', 'DBUS_TRACE_KEY': 'MY_TRACE'}})
    settings = ConnectionDelaySettings.from_config(cfg)
    assert settings.connection_seconds == 7 and settings.enabled is True
    assert cfg.get('DBUS.TRACE', str, env_key=cfg.get('ENV.DBUS_TRACE_KEY', str)) == 'true'
    # The registered default explicit name is also absolute, not silently renamed.
    monkeypatch.delenv('NS_ENV_DELAY_SECONDS_KEY')
    monkeypatch.setenv('ASHA_DELAY_CONNECTION_SECONDS', '3')
    assert ConnectionDelaySettings.from_config(cfg).connection_seconds == 3


def test_gatt_bootstrap_legacy_canonical_argument_does_not_pin_old_namespace(monkeypatch):
    from asha_manager.app.wiring import _gatt_get
    monkeypatch.setenv('ASHA_GATT_VOLUME_VALUE', '0xA0')
    monkeypatch.setenv('NS_GATT_VOLUME_VALUE', '0xB0')
    cfg = resolver({'ENV': {'PREFIX': 'NS_'},
                    'GATT': {'VOLUME_VALUE': '0xC0', 'Volume': {'Value': '0xD0'}}},
                   ['--gatt-volume-value', '0xE0'])
    def read(name='ASHA_GATT_VOLUME_VALUE'):
        return _gatt_get(cfg, 'GATT.Volume.Value', 'GATT.VOLUME_VALUE', str, '0xff', name, 'gatt_volume_value')
    assert read() == '0xB0'
    monkeypatch.delenv('NS_GATT_VOLUME_VALUE')
    assert read() == '0xE0'  # not old-namespace ENV
    monkeypatch.setenv('ABSOLUTE_VOLUME', '0x90')
    assert read('ABSOLUTE_VOLUME') == '0x90'
    no_cli = resolver({'ENV': {'PREFIX': 'NS_'},
                       'GATT': {'VOLUME_VALUE': '0xC0', 'Volume': {'Value': '0xD0'}}})
    assert _gatt_get(no_cli, 'GATT.Volume.Value', 'GATT.VOLUME_VALUE', str, '0xff',
                     'ASHA_GATT_VOLUME_VALUE', 'gatt_volume_value') == '0xD0'


def test_custom_namespace_reaches_cached_device_enumeration_command(monkeypatch):
    from asha_manager.bluetooth.cache import BluetoothCache
    monkeypatch.setenv('ASHA_ENV_PREFIX', 'NS_')
    monkeypatch.setenv('NS_BTP_BLUETOOTHCTL_CMD', '["configured-tool", "--flag"]')
    monkeypatch.setenv('NS_BT_CACHE_DEVICES_COMMAND', 'custom devices')
    monkeypatch.setenv('ASHA_BTP_BLUETOOTHCTL_CMD', '["wrong-tool"]')
    cfg = resolver(); settings = bootstrap_settings('cache_settings', cfg)
    cache = BluetoothCache(settings, Mock())
    monkeypatch.setenv('ASHA_ENV_PREFIX', 'CHANGED_')
    monkeypatch.setenv('NS_BTP_BLUETOOTHCTL_CMD', '["mutated-tool"]')
    monkeypatch.setenv('NS_BT_CACHE_DEVICES_COMMAND', 'mutated command')
    with patch('asha_manager.bluetooth.cache.cached_cmd', return_value='Device AA:BB:CC:DD:EE:FF Aid') as cmd:
        assert cache.get_devices() == {'AA:BB:CC:DD:EE:FF': 'Aid'}
    assert cmd.call_args.args[0] == ['configured-tool', '--flag', 'custom devices']


def test_namespace_overlay_does_not_claim_live_application_or_retarget_loader(monkeypatch):
    from asha_manager.config.change_handler import ConfigChangeHandler
    from asha_manager.core.event_bus import EventBus
    monkeypatch.setenv('OLD_GTK_WINDOW_WIDTH', '401')
    monkeypatch.setenv('NEW_GTK_WINDOW_WIDTH', '502')
    cfg = SessionConfig(resolver({'ENV': {'PREFIX': 'OLD_'}}))
    old, new = cfg.set('ENV.PREFIX', 'NEW_')
    bus = EventBus(); events = []; restarts = []
    bus.subscribe('ConfigChanged', events.append); bus.subscribe('BackendRestartRequired', restarts.append)
    handler = ConfigChangeHandler(bus, Mock(), None)
    # Even a registered callback cannot hot-swap this construction contract.
    applier = Mock(); handler.register_live_applier('ENV.PREFIX', applier)
    assert handler.handle_change('ENV.PREFIX', old, new) is False
    assert handler.classify('ENV.PREFIX') == 'session_restart'
    assert not events[-1].applied_live and not events[-1].restart_backend
    assert not restarts; applier.assert_not_called()
    assert cfg.get('GTK.WINDOW_WIDTH', int) == 401


@pytest.mark.parametrize('origin', ['env', 'cli', 'json'])
def test_bad_prefix_aborts_bootstrap_before_any_startup_side_effect(monkeypatch, origin, capsys):
    from asha_manager.app import wiring as bootstrap
    argv = ['--enable-bluetooth', '--asha-extra-args', '["--dummy"]']
    data = {}
    if origin == 'env':
        monkeypatch.setenv('ASHA_ENV_PREFIX', 'bad=prefix')
    elif origin == 'cli':
        argv += ['--env-prefix', 'bad=prefix']
    else:
        argv += ['--config', '/not-a-real-config.json']
        data = {'ENV': {'PREFIX': 'bad=prefix'}}
    # List parsing itself is pure coercion, not hidden environment resolution.
    args = build_cli_parser().parse_args(argv)
    with patch('builtins.open', mock_open(read_data=json.dumps(data))) as opened, \
         patch.object(bootstrap, 'setup_logging') as logging, \
         patch.object(bootstrap, 'ProcessLockManager') as locks, \
         patch('asha_manager.bluetooth.startup.enable_bluetooth') as enable, \
         patch('asha_manager.bluetooth.startup.prepare_bluetooth_os') as prepare:
        with pytest.raises(SystemExit) as error:
            bootstrap.Bootstrap.create(args)
        assert error.value.code == DEFAULTS['APP']['EXIT_CODE_CONFIG_ERROR']
        logging.assert_not_called(); locks.assert_not_called()
        enable.assert_not_called(); prepare.assert_not_called()
        if origin != 'json':
            opened.assert_not_called()
    assert 'ENV.PREFIX' in capsys.readouterr().err


def test_higher_priority_valid_prefix_beats_invalid_lower_priority_json(monkeypatch):
    monkeypatch.setenv('ASHA_ENV_PREFIX', 'VALID_')
    cfg = resolver({'ENV': {'PREFIX': 'bad=prefix'}})
    assert cfg.get('ENV.PREFIX', str) == 'VALID_'
    assert not any('ENV.PREFIX' in error for error in ConfigValidator.validate(cfg, CONFIG_SCHEMA))


def test_custom_namespace_false_reaches_manual_gatt_guard(monkeypatch):
    from asha_manager.bluetooth.manual_gatt import ManualGattController
    from asha_manager.core.event_bus import EventBus
    monkeypatch.setenv('NS_GTK_GATT_ALLOW', 'false')
    monkeypatch.setenv('ASHA_GTK_GATT_ALLOW', 'true')
    cfg = resolver({'ENV': {'PREFIX': 'NS_'}, 'GTK': {'GATT': {'ALLOW': True}}},
                   ['--gtk-gatt-allow'])
    backend = Mock(); devices = Mock(); devices.list_connected.return_value = [('AA', 'Aid', 'primary')]
    controller = ManualGattController(cfg, backend, devices, EventBus(), Mock())
    try:
        controller.start()
        assert controller.submit('0xff', 1) is None
        backend.write_manual_characteristic.assert_not_called()
        # An unrelated registered False still wins over a True call-site fallback.
        assert cfg.get('DBUS.AGENT_PROCEED_ON_FAILURE', bool, True) is False
    finally:
        controller.shutdown()


def test_cli_help_explains_bootstrap_and_absolute_name_exceptions():
    help_text = ' '.join(build_cli_parser().format_help().split())
    assert 'ASHA_ENV_PREFIX is the fixed bootstrap anchor' in help_text
    assert 'explicit ENV.*_KEY names remain absolute' in help_text

