"""bluetoothctl pool write-confirmation protocol: GATT_METHOD, markers, UUID hint.

The pool's processes are fakes; no bluetoothctl, Bluetooth or radio operation runs.
"""
import os
from dataclasses import FrozenInstanceError
from types import SimpleNamespace as NS
from unittest.mock import Mock, patch

import pytest

from asha_manager.bluetooth.bluetoothctl import pool as module
from asha_manager.bluetooth.bluez_state import normalize_service_uuid
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import BluetoothctlWriteProtocolSettings as Protocol
from test_configuration_rewiring import ROOT, bootstrap_settings, config
from test_no_device_startup import invoke
from test_configuration_rewiring import force_fields

KEYS = tuple(Protocol.CONFIG_KEYS.values())
MAC, UUID, VALUE = 'AA:BB:CC:DD:EE:FF', DEFAULTS['GATT']['VOLUME_ID'], 'ff'


@pytest.fixture(autouse=True)
def environment():
    clean = {k: v for k, v in os.environ.items() if not k.startswith('ASHA_')}
    with patch.dict('os.environ', clean, clear=True):
        yield


def pool(btp=None, process=None):
    cfg = config({'BTP': dict(btp or {}), 'DBUS': {'AGENT': True}})  # AGENT: no processes at construction
    owner = module.BluetoothctlPool(bootstrap_settings('pool_settings', cfg), cfg, Mock())
    owner._new_process = Mock(side_effect=AssertionError('no real bluetoothctl'))
    if process is not None:
        owner._pool.append(process)
    return owner


class FakeProcess:
    """bluetoothctl stand-in: answers connect/select/write/echo with fixed text."""

    def __init__(self, write_reply, echo_reply=None):
        self.sent = []
        self.write_reply, self.echo_reply = write_reply, echo_reply

    def send(self, text, wait_for=None, timeout=None):
        self.sent.append((text, wait_for))
        verb = text.split(' ', 1)[0]
        if verb == DEFAULTS['BTP']['CONNECT_CMD']:
            return DEFAULTS['BTP']['CONNECT_MARKER']
        if text.startswith(DEFAULTS['BTP']['GATT_WRITE_CMD']):
            return self.write_reply
        if verb == DEFAULTS['BTP']['ECHO_CMD']:
            return self.echo_reply if self.echo_reply is not None else text.split(' ', 1)[1]
        return ''

    def is_alive(self):
        return True

    def close(self, *args, **kwargs):
        pass


# ------------------------------------------------------------------ profile
def test_defaults_come_from_the_registry_and_the_profile_is_frozen():
    profile = Protocol.from_config(config())
    assert profile == Protocol()
    for name, key in Protocol.CONFIG_KEYS.items():
        section, option = key.split('.')
        assert getattr(profile, name) == DEFAULTS[section][option]
    with pytest.raises(FrozenInstanceError):
        profile.gatt_method = 'returncode'


@pytest.mark.parametrize('key,values', [
    ('BTP.GATT_METHOD', ('returncode', 'echo', 'returncode')),
    ('BTP.WRITE_SUCCESS_MARKER', ('JSON ok', 'CLI ok', 'ENV ok')),
    ('BTP.MARKER_PREFIX', ('__J_', '__C_', '__E_')),
    ('BTP.SERVICES_RESOLVED_UUID_HINT', ('180f', '0x1850', '0000fdf0-0000-1000-8000-00805f9b34fb'))],
    ids=lambda value: value if isinstance(value, str) else '')
def test_env_cli_json_precedence_reaches_the_profile(key, values):
    field = next(name for name, k in Protocol.CONFIG_KEYS.items() if k == key)
    json_value, cli_value, env_value = values
    data, argv = {'BTP': {key.split('.')[1]: json_value}}, ['--' + key.lower().replace('.', '-').replace('_', '-') + '=' + cli_value]
    assert getattr(Protocol.from_config(config(data)), field) == json_value
    assert getattr(Protocol.from_config(config(data, argv)), field) == cli_value
    with patch.dict('os.environ', {'ASHA_' + key.replace('.', '_'): env_value}):
        assert getattr(Protocol.from_config(config(data, argv)), field) == env_value


def test_accepted_hints_are_exactly_what_the_normalizer_accepts():
    for hint in ('', ' ', 'FDF0', '0xfdf0', '180F', '0000FDF0-0000-1000-8000-00805F9B34FB'):
        Protocol(services_resolved_uuid_hint=hint)
        assert (normalize_service_uuid(hint) is None) == (not hint.strip())
    for hint in ('fdf', 'fdf0x', 'zzzz', '0000fdf0', '0000fdf0-0000-1000-8000-00805f9b34fbx'):
        with pytest.raises(ValueError, match='BTP.SERVICES_RESOLVED_UUID_HINT'):
            Protocol(services_resolved_uuid_hint=hint)
        assert normalize_service_uuid(hint) is None  # previously a silent proxy disablement


# ------------------------------------------------------------------ consumer
@pytest.mark.parametrize('method,called', [('echo', '_execute_echo'), ('returncode', '_execute_returncode')])
def test_gatt_method_selects_the_confirmation_path(method, called):
    owner = pool({'GATT_METHOD': method})
    other = '_execute_returncode' if called == '_execute_echo' else '_execute_echo'
    with patch.object(owner, called, return_value=True) as chosen, patch.object(owner, other) as unused, \
         patch.object(ConfigResolver, 'get', side_effect=AssertionError('late read')):
        assert owner.execute(MAC, UUID, VALUE) is True
    chosen.assert_called_once()
    unused.assert_not_called()


def test_echo_mode_waits_for_the_configured_markers():
    proc = FakeProcess(write_reply='[custom] written ok')
    owner = pool({'WRITE_SUCCESS_MARKER': 'written ok', 'MARKER_PREFIX': '@@probe-'}, proc)
    assert owner.execute(MAC, UUID, VALUE) is True
    waits = [wait for _text, wait in proc.sent]
    assert 'written ok' in waits and '@@probe-1' in waits
    assert any(text.endswith(' @@probe-1') for text, _wait in proc.sent)


def test_echo_mode_refuses_success_without_the_configured_write_marker():
    proc = FakeProcess(write_reply=DEFAULTS['BTP']['WRITE_SUCCESS_MARKER'])  # the default text, not the configured one
    owner = pool({'WRITE_SUCCESS_MARKER': 'written ok'}, proc)
    assert owner.execute(MAC, UUID, VALUE) is False
    assert not any(text.startswith(DEFAULTS['BTP']['ECHO_CMD'] + ' ') for text, _wait in proc.sent)


@pytest.mark.parametrize('hint,normalized', [('', None), ('180F', '0000180f-0000-1000-8000-00805f9b34fb'),
                                             ('0x1850', '00001850-0000-1000-8000-00805f9b34fb')])
def test_uuid_hint_is_normalized_once_at_capture(hint, normalized):
    owner = pool({'SERVICES_RESOLVED_UUID_HINT': hint})
    assert owner._srv_uuid_hint == normalized


def test_invalid_carrier_values_are_rejected_before_pool_processes():
    cfg = config({'DBUS': {'AGENT': False}})
    settings = bootstrap_settings('pool_settings', cfg)
    force_fields(settings, marker_prefix='two\nlines')
    with patch.object(module.BluetoothctlPool, '_new_process') as spawn, pytest.raises(ValueError, match='BTP.MARKER_PREFIX'):
        module.BluetoothctlPool(settings, cfg, Mock())
    spawn.assert_not_called()


# ------------------------------------------------------------------ validation
INVALID = [
    ({'GATT_METHOD': 'shell'}, "BTP.GATT_METHOD: 'shell' (str); expected one of ['echo', 'returncode']"),
    ({'WRITE_SUCCESS_MARKER': '  '}, 'BTP.WRITE_SUCCESS_MARKER requires nonblank single-line text without NUL'),
    ({'WRITE_SUCCESS_MARKER': 'ok\r\n'}, 'BTP.WRITE_SUCCESS_MARKER requires nonblank single-line text without NUL'),
    ({'MARKER_PREFIX': ''}, 'BTP.MARKER_PREFIX requires nonblank single-line text without NUL'),
    ({'MARKER_PREFIX': 'a\u0000b'}, 'BTP.MARKER_PREFIX requires nonblank single-line text without NUL'),
    ({'SERVICES_RESOLVED_UUID_HINT': 'fdf'}, 'BTP.SERVICES_RESOLVED_UUID_HINT must be empty, a 16-bit UUID'),
    ({'SERVICES_RESOLVED_UUID_HINT': 5}, 'BTP.SERVICES_RESOLVED_UUID_HINT: 5 (int); expected string'),
]


@pytest.mark.parametrize('values,message', INVALID)
def test_invalid_values_are_reported_once_by_preflight(values, message):
    errors = ConfigValidator.validate(config({'BTP': values}), CONFIG_SCHEMA)
    assert len(errors) == 1 and message in errors[0], errors


@pytest.mark.parametrize('values,message', INVALID[1::2])
def test_invalid_values_stop_bootstrap_before_any_startup_effect(tmp_path, values, message, capsys):
    code = invoke(tmp_path, {'BTP': values, 'APP': {'PRIMARY_DEVICES': ['Aid']}})
    assert code == DEFAULTS['APP']['EXIT_CODE_CONFIG_ERROR']
    assert message in capsys.readouterr().err


@pytest.mark.parametrize('field,bad', [('gatt_method', 'ECHO'), ('gatt_method', None), ('write_success_marker', None),
                                       ('write_success_marker', 'a\nb'), ('marker_prefix', '\t'),
                                       ('services_resolved_uuid_hint', None), ('services_resolved_uuid_hint', 'x')])
def test_invalid_direct_values_are_rejected(field, bad):
    with pytest.raises(ValueError):
        Protocol(**{field: bad})
    assert Protocol.capture(NS(gatt_method='returncode')).gatt_method == 'returncode'


# ------------------------------------------------------------------ classification and source audit
@pytest.mark.parametrize('key', KEYS)
def test_keys_are_session_restart_construction_contracts(key):
    handler = ConfigChangeHandler(Mock(), Mock(), None)
    assert key in ConfigChangeHandler.CONSTRUCTION_KEYS
    assert handler.classify(key) == 'session_restart' and handler.handle_change(key, 'a', 'b') is False


def test_no_default_substitution_remains_in_bootstrap():
    source = (ROOT / 'app/wiring.py').read_text()
    for key in KEYS:
        section, name = key.split('.')
        assert f"DEFAULTS['{section}']['{name}']" not in source, key
    pool_source = (ROOT / 'bluetooth/bluetoothctl/pool.py').read_text()
    assert 'settings.marker_prefix' not in pool_source and 'settings.gatt_method' not in pool_source
    assert 'getattr(settings, "services_resolved_uuid_hint"' not in pool_source

