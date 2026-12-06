"""D-Bus trace gate profile: DBUS.TRACE and the ENV trace names/tokens.

The native backend runs as an isolated copy over the recording dbus stub; the
proxy facade is built with DBUS.AGENT=true, so no worker or bus starts.
"""
import importlib.util
import os
import sys
from dataclasses import FrozenInstanceError
from unittest.mock import Mock, patch

import pytest

from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import DBusTraceSettings
from asha_manager.core.events import BackendRestartRequired
from test_configuration_rewiring import ROOT, config
from test_no_device_startup import invoke
from _bluez_stub import _install_dbus_stub

KEYS = ('DBUS.TRACE', 'ENV.DBUS_TRACE_KEY', 'ENV.TRUTHY_VALUES', 'ENV.FALSY_VALUES')


@pytest.fixture(autouse=True)
def environment():
    clean = {k: v for k, v in os.environ.items() if not k.startswith('ASHA_') and k != 'MY_TRACE'}
    with patch.dict('os.environ', clean, clear=True):
        yield


@pytest.fixture
def native():
    with patch.dict(sys.modules):
        _install_dbus_stub()
        spec = importlib.util.spec_from_file_location(
            'asha_manager.bluetooth.backend._trace_test', ROOT / 'bluetooth/backend/dbus.py')
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        yield module


def proxy(native, data):
    data = dict(data)
    data['DBUS'] = dict(data.get('DBUS', {}), AGENT=True)
    return native.DbusProxy(config(data), Mock())


# ------------------------------------------------------------------ profile
def test_defaults_come_from_the_registry():
    profile = DBusTraceSettings.from_config(config())
    assert profile == DBusTraceSettings()
    assert (profile.env_key, profile.value, profile.mode) == (DEFAULTS['ENV']['DBUS_TRACE_KEY'], '', 'default')
    assert profile.truthy == tuple(DEFAULTS['ENV']['TRUTHY_VALUES'])
    assert profile.falsy == tuple(DEFAULTS['ENV']['FALSY_VALUES'])
    with pytest.raises(FrozenInstanceError):
        profile.mode = 'on'


@pytest.mark.parametrize('value,mode', [('', 'default'), ('maybe', 'default'), (' ON ', 'on'), ('Yes', 'on'),
                                        ('0', 'off'), ('OFF', 'off')])
def test_value_selects_the_mode_case_insensitively(value, mode):
    assert DBusTraceSettings(value=value).mode == mode


def test_scalar_tokens_are_compared_as_text_and_truthy_wins_an_overlap():
    profile = DBusTraceSettings(truthy=[1, True, 'Enable '], falsy=[0, 'enable'], value='ENABLE')
    assert profile.truthy == ('1', 'true', 'enable') and profile.falsy == ('0', 'enable')
    assert profile.mode == 'on'
    assert DBusTraceSettings(truthy=['x'], falsy=[None], value='None').mode == 'off'


def test_env_cli_json_precedence_for_every_key():
    data = {'ENV': {'DBUS_TRACE_KEY': 'J_TRACE', 'TRUTHY_VALUES': ['j']}, 'DBUS': {'TRACE': 'j'}}
    assert DBusTraceSettings.from_config(config(data)).mode == 'on'
    argv = ['--env-dbus-trace-key=C_TRACE', '--env-truthy-values=c', '--dbus-trace=c']
    cli = DBusTraceSettings.from_config(config(data, argv))
    assert (cli.env_key, cli.truthy, cli.value, cli.mode) == ('C_TRACE', ('c',), 'c', 'on')
    env = {'ASHA_ENV_DBUS_TRACE_KEY': 'E_TRACE', 'ASHA_ENV_TRUTHY_VALUES': 'e', 'E_TRACE': 'e'}
    with patch.dict('os.environ', env):
        found = DBusTraceSettings.from_config(config(data, argv))
    assert (found.env_key, found.truthy, found.value, found.mode) == ('E_TRACE', ('e',), 'e', 'on')


def test_the_configured_environment_name_replaces_the_canonical_one():
    data = {'ENV': {'DBUS_TRACE_KEY': 'MY_TRACE', 'TRUTHY_VALUES': ['enable']}}
    with patch.dict('os.environ', {'MY_TRACE': 'Enable', 'ASHA_DBUS_TRACE': '0'}):
        assert DBusTraceSettings.from_config(config(data)).mode == 'on'
    with patch.dict('os.environ', {'ASHA_DBUS_TRACE': '0'}):
        assert DBusTraceSettings.from_config(config(data)).mode == 'default'
        assert DBusTraceSettings.from_config(config()).mode == 'off'  # default name, default tokens


# ------------------------------------------------------------------ consumer
@pytest.mark.parametrize('trace,level', [('on', 'info'), ('off', None), ('', 'debug')])
def test_the_proxy_publishes_the_captured_gate(native, trace, level):
    owner = proxy(native, {'DBUS': {'TRACE': trace}})
    assert owner._trace_settings.value == trace
    logger = Mock()
    with patch.dict('os.environ', {'ASHA_DBUS_TRACE': '1' if trace != 'on' else '0'}), \
         patch.object(ConfigResolver, 'get', side_effect=AssertionError('late read')):
        native._trace(logger, 'line %s', 1)  # no environment or configuration read after capture
    calls = {name: getattr(logger, name).call_count for name in ('info', 'debug')}
    assert calls == {'info': int(level == 'info'), 'debug': int(level == 'debug')}


def test_custom_tokens_reach_the_published_gate(native):
    owner = proxy(native, {'ENV': {'TRUTHY_VALUES': ['verbose'], 'FALSY_VALUES': ['silent']},
                           'DBUS': {'TRACE': 'Silent'}})
    assert (native._TRACE_TRUTHY, native._TRACE_FALSY, native._TRACE_ENV_MODE) == (('verbose',), ('silent',), 'off')
    assert owner._trace_settings.mode == 'off'


def test_invalid_trace_settings_are_rejected_before_proxy_resources(native):
    with patch.object(native.queue, 'Queue') as make_queue, pytest.raises(ValueError, match='must not contain blank'):
        proxy(native, {'ENV': {'FALSY_VALUES': ['0', ' ']}})
    make_queue.assert_not_called()


# ------------------------------------------------------------------ validation
INVALID = [
    ({'ENV': {'TRUTHY_VALUES': []}}, 'D-Bus trace gate: ENV.TRUTHY_VALUES requires a nonempty list of scalar tokens'),
    ({'ENV': {'TRUTHY_VALUES': ['on', '  ']}}, 'ENV.TRUTHY_VALUES must not contain blank tokens'),
    ({'ENV': {'FALSY_VALUES': ['']}}, 'ENV.FALSY_VALUES must not contain blank tokens'),
    ({'ENV': {'TRUTHY_VALUES': [{}]}}, 'expected scalar trace tokens, not nested lists or objects'),
    ({'ENV': {'DBUS_TRACE_KEY': ''}}, 'ENV.DBUS_TRACE_KEY requires a nonempty environment name without NUL or ='),
    ({'ENV': {'DBUS_TRACE_KEY': 'A=B'}}, 'ENV.DBUS_TRACE_KEY requires a nonempty environment name without NUL or ='),
    ({'ENV': {'DBUS_TRACE_KEY': 7}}, 'ENV.DBUS_TRACE_KEY: 7 (int); expected string'),
    ({'DBUS': {'TRACE': 5}}, 'DBUS.TRACE: 5 (int); expected string'),
]


@pytest.mark.parametrize('data,message', INVALID)
def test_invalid_values_are_reported_once_by_preflight(data, message):
    errors = ConfigValidator.validate(config(data), CONFIG_SCHEMA)
    assert len(errors) == 1 and message in errors[0], errors


@pytest.mark.parametrize('data,message', INVALID[::2])
def test_invalid_values_stop_bootstrap_before_any_startup_effect(tmp_path, data, message, capsys):
    code = invoke(tmp_path, dict(data, APP={'PRIMARY_DEVICES': ['Aid']}))
    assert code == DEFAULTS['APP']['EXIT_CODE_CONFIG_ERROR']
    assert message in capsys.readouterr().err


@pytest.mark.parametrize('field,bad', [('env_key', None), ('env_key', 'X\0'), ('truthy', ()), ('truthy', 'on'),
                                       ('falsy', [['0']]), ('falsy', ['\t']), ('value', None), ('value', 1)])
def test_invalid_direct_values_are_rejected(field, bad):
    with pytest.raises(ValueError):
        DBusTraceSettings(**{field: bad})


# ------------------------------------------------------------------ classification and source audit
@pytest.mark.parametrize('key', KEYS)
def test_keys_are_session_restart_construction_contracts(key):
    bus = Mock()
    handler = ConfigChangeHandler(bus, Mock(), None)
    applier = Mock()
    handler.register_live_applier(key, applier)
    assert key in ConfigChangeHandler.CONSTRUCTION_KEYS
    assert handler.classify(key) == 'session_restart'
    assert handler.handle_change(key, 'old', 'new') is False
    applier.assert_not_called()
    assert not any(isinstance(c.args[0], BackendRestartRequired) for c in bus.publish.call_args_list)


def test_no_trace_configuration_reads_or_literal_defaults_remain():
    source = (ROOT / 'bluetooth/backend/dbus.py').read_text()
    for key in KEYS:
        assert f'"{key}"' not in source and f"'{key}'" not in source, key
    assert '"ASHA_DBUS_TRACE"' not in source and '("1", "true", "yes", "on")' not in source

