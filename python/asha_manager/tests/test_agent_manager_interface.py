"""DBUS.AGENT_MANAGER_IFACE, a new registered setting.

The native backend runs as an isolated copy over the recording dbus stub. No
bus, Bluetooth or radio operation runs.
"""
import importlib.util
import os
import sys
from types import SimpleNamespace as NS
from unittest.mock import Mock, patch

import pytest

from asha_manager.cli import build_cli_parser
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import BluezProtocolSettings, configuration_options
from asha_manager.core.events import BackendRestartRequired
from test_configuration_rewiring import ROOT, config
from test_no_device_startup import invoke
from _bluez_stub import _StubSystemBus, _install_dbus_stub

KEY = 'DBUS.AGENT_MANAGER_IFACE'
DEFAULT = 'org.bluez.AgentManager1'


@pytest.fixture(autouse=True)
def environment():
    clean = {k: v for k, v in os.environ.items() if not k.startswith('ASHA_')}
    with patch.dict('os.environ', clean, clear=True):
        yield


@pytest.fixture
def native():
    with patch.dict(sys.modules):
        _install_dbus_stub()
        spec = importlib.util.spec_from_file_location(
            'asha_manager.bluetooth.backend._agent_manager_test', ROOT / 'bluetooth/backend/dbus.py')
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        yield module


def agent_calls(native, iface):
    calls = []

    def factory(obj, name):
        return NS(RegisterAgent=lambda *a, **k: calls.append((name, 'RegisterAgent')),
                  UnregisterAgent=lambda *a, **k: calls.append((name, 'UnregisterAgent')))
    return calls, patch.object(native.dbus, 'Interface', side_effect=factory)


def test_registered_with_the_historical_name_as_default():
    assert DEFAULTS['DBUS']['AGENT_MANAGER_IFACE'] == DEFAULT
    options = {option.key: option for option in configuration_options()}
    # The catalog and the per-key matrix stay one-to-one as settings are added
    # (511 when this key was introduced, 512 after DBUS.PAIR_PROXY_MARGIN).
    import csv
    with open(ROOT / 'tests' / 'validation' / 'configurability_matrix.csv', newline='') as handle:
        matrix_keys = {row['key'] for row in csv.DictReader(handle)}
    assert KEY in options and set(options) == matrix_keys and options[KEY].default == DEFAULT
    assert (options[KEY].cli_flag, options[KEY].env_name) == ('--dbus-agent-manager-iface',
                                                              'ASHA_DBUS_AGENT_MANAGER_IFACE')
    assert CONFIG_SCHEMA[KEY] == {'type': str}
    assert BluezProtocolSettings.from_config(config()).agent_manager_iface == DEFAULT


def test_env_cli_json_precedence_reaches_the_protocol_profile():
    data = {'DBUS': {'AGENT_MANAGER_IFACE': 'json.AgentManager1'}}
    argv = ['--dbus-agent-manager-iface=cli.AgentManager1']
    assert BluezProtocolSettings.from_config(config(data)).agent_manager_iface == 'json.AgentManager1'
    assert BluezProtocolSettings.from_config(config(data, argv)).agent_manager_iface == 'cli.AgentManager1'
    with patch.dict('os.environ', {'ASHA_DBUS_AGENT_MANAGER_IFACE': 'env.AgentManager1'}):
        assert BluezProtocolSettings.from_config(config(data, argv)).agent_manager_iface == 'env.AgentManager1'
    assert vars(build_cli_parser().parse_args(argv))['dbus_agent_manager_iface'] == 'cli.AgentManager1'


@pytest.mark.parametrize('name,expected', [(None, DEFAULT), ('test.AgentManager9', 'test.AgentManager9')])
def test_register_and_unregister_use_the_captured_name(native, name, expected):
    data = {'AGENT': True}
    if name:
        data['AGENT_MANAGER_IFACE'] = name
    iface = native.BluezDBusInterface(config({'DBUS': data}), Mock())
    iface.bus = Mock()
    iface.bus.get_name_owner.return_value = ':1.7'
    iface._lifecycle_agent = Mock()
    calls, recording = agent_calls(native, iface)
    with recording, patch.object(ConfigResolver, 'get', side_effect=AssertionError('late read')):
        iface.begin_register_lifecycle_agent(Mock())
        iface._agent_registered, iface._agent_owner = True, ':1.7'  # as after a successful registration
        iface.begin_unregister_lifecycle_agent(Mock())
    assert calls == [(expected, 'RegisterAgent'), (expected, 'UnregisterAgent')]


def test_new_instances_fall_back_to_the_registry_default(native):
    bare = native.BluezDBusInterface.__new__(native.BluezDBusInterface)
    assert bare._iface('agent_manager') == DEFAULT


@pytest.mark.parametrize('value,message', [
    ('AgentManager1', 'DBUS.AGENT_MANAGER_IFACE must be a valid D-Bus interface name'),
    ('org.bluez.Agent-Manager1', 'DBUS.AGENT_MANAGER_IFACE must be a valid D-Bus interface name'),
    (DEFAULTS['DBUS']['ADAPTER_IFACE'], 'DBUS.ADAPTER_IFACE and DBUS.AGENT_MANAGER_IFACE must name different interfaces'),
    (DEFAULTS['DBUS']['PROPERTIES_IFACE'], 'DBUS.PROPERTIES_IFACE and DBUS.AGENT_MANAGER_IFACE must name different interfaces'),
    (7, 'DBUS.AGENT_MANAGER_IFACE: 7 (int); expected string')])
def test_invalid_values_are_preflight_errors(value, message):
    errors = ConfigValidator.validate(config({'DBUS': {'AGENT_MANAGER_IFACE': value}}), CONFIG_SCHEMA)
    assert len(errors) == 1 and message in errors[0], errors


def test_invalid_value_stops_bootstrap_and_the_native_backend_before_effects(tmp_path, native, capsys):
    code = invoke(tmp_path, {'DBUS': {'AGENT_MANAGER_IFACE': 'bad'}, 'APP': {'PRIMARY_DEVICES': ['Aid']}})
    assert code == DEFAULTS['APP']['EXIT_CODE_CONFIG_ERROR']
    assert 'DBUS.AGENT_MANAGER_IFACE must be a valid D-Bus interface name' in capsys.readouterr().err
    before = len(_StubSystemBus.sysbus_calls)
    with pytest.raises(ValueError):
        native.BluezDBusInterface(config({'DBUS': {'AGENT': True, 'AGENT_MANAGER_IFACE': 'bad'}}), Mock())
    assert len(_StubSystemBus.sysbus_calls) == before


def test_key_is_a_session_restart_construction_contract():
    bus = Mock()
    handler = ConfigChangeHandler(bus, Mock(), None)
    applier = Mock()
    handler.register_live_applier(KEY, applier)
    assert KEY in ConfigChangeHandler.CONSTRUCTION_KEYS
    assert handler.classify(KEY) == 'session_restart'
    assert handler.handle_change(KEY, DEFAULT, 'x.Y1') is False
    applier.assert_not_called()
    assert not any(isinstance(c.args[0], BackendRestartRequired) for c in bus.publish.call_args_list)


def test_no_literal_agent_manager_name_remains_in_the_backend():
    source = (ROOT / 'bluetooth/backend/dbus.py').read_text()
    assert f'"{DEFAULT}"' not in source and f"'{DEFAULT}'" not in source

