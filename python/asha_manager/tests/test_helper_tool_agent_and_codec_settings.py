"""Formerly hardcoded helpers, paths, Agent1 arguments, CLI
reader tools, helper-command codec, ASHA readiness codec and window text.

Each key follows the same contract as every other registered setting: registry
default equal to the old literal, auto-derived CLI/ENV names, ENV > CLI > JSON
precedence into its construction profile, SessionConfig overlay, single
preflight error for invalid values, session-restart classification and a real
consumer. No bus, radio, sudo or privileged command runs.
"""
import ast
import contextlib
import importlib.util
import os
import sys
import types
from types import SimpleNamespace as NS
from unittest.mock import Mock, patch

import pytest

from asha_manager.cli import build_cli_parser
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.settings import (
    AgentRegistrationSettings, AshaStartupReadinessSettings, ControllerSettings,
    DBusPathCacheSettings, GtkSettings, HelperTextSettings, StartupSettings,
    configuration_options,
)
from asha_manager.bluetooth import dbus_property, startup
from asha_manager.process import helper_text, subprocess_cache
from test_configuration_rewiring import ROOT, config
from _bluez_stub import _install_dbus_stub

MAC = '0A:0B:0C:0D:0E:10'
PATH_DEFAULT = '/org/bluez/hci0/dev_0A_0B_0C_0D_0E_10'

# The literal each key replaced, per key.
HISTORIC = {
    'STARTUP.RFKILL_SYSFS_DIR': '/sys/class/rfkill',
    'STARTUP.SERVICE_STATUS_CMD': ['systemctl', 'is-active', 'bluetooth.service'],
    'STARTUP.SERVICE_START_CMD': ['systemctl', '--no-ask-password', 'start', 'bluetooth.service'],
    'STARTUP.RFKILL_UNBLOCK_CMD': ['rfkill', 'unblock', 'bluetooth'],
    'CONTROLLER.RFKILL_DEVICE': '/dev/rfkill',
    'DBUS.DEVICE_PATH_FMT': '/org/bluez/%s/dev_%s',
    'DBUS.PROP_TOOL_ORDER': ['busctl', 'dbus-send', 'gdbus'],
    'DBUS.PROP_BUSCTL_COMMAND': ['busctl'],
    'DBUS.PROP_DBUS_SEND_COMMAND': ['dbus-send'],
    'DBUS.PROP_GDBUS_COMMAND': ['gdbus'],
    'DBUS.AGENT_MANAGER_PATH': '/org/bluez',
    'DBUS.AGENT_PATH': '/org/asha_manager/agent',
    'DBUS.AGENT_CAPABILITY': 'NoInputNoOutput',
    'DBUS.AGENT_IFACE': 'org.bluez.Agent1',
    'CMD.ENCODING': '',
    'CMD.DECODE_ERRORS': 'strict',
    'GTK.RESTART_BUTTON_LABEL': 'Restart GUI',
    'GTK.DEVICES_NONE_TEXT': 'Devices: none',
    'GTK.DEVICES_PREFIX': 'Devices: ',
    'GTK.APPLY_BUTTON_LABEL': 'Apply',
    'GTK.RESET_BUTTON_LABEL': 'Reset to startup',
    'GTK.RESET_BUTTON_TOOLTIP': 'Restore resolved startup configuration (ENV/CLI/file), not factory defaults',
    'GTK.LATENCY_HEADING': 'Latency Settings (ms)',
    'GTK.GATT_VOLUME_HEADING': 'GATT Volume (hex)',
    'GTK.GATT_TRIGGER_LABEL': 'Trigger GATT',
    'GTK.GATT_INVALID_PLACEHOLDER': 'Invalid configured volume',
    'GTK.GATT_VOLUME_TOOLTIP': 'Configured automatic ASHA volume (GATT.VOLUME_VALUE); not write confirmation',
    'GTK.GATT_MIXED_PLACEHOLDER': 'Different device values',
    'GTK.GATT_UNREADABLE_PLACEHOLDER': 'Read unavailable',
    'GTK.GATT_APPLIED_TOOLTIP_HEADER': 'Last applied (backend-confirmed, not readback):',
}
KEYS = sorted(HISTORIC)
PROFILE = {'STARTUP': StartupSettings, 'CONTROLLER': ControllerSettings, 'CMD': HelperTextSettings,
           'GTK': GtkSettings}
AGENT_FIELDS = {v: k for k, v in AgentRegistrationSettings.CONFIG_KEYS.items()}
HELPER_FIELDS = {v: k for k, v in HelperTextSettings.CONFIG_KEYS.items()}


def profile_value(key, cfg):
    section, name = key.split('.')
    if key in AGENT_FIELDS:
        return getattr(AgentRegistrationSettings.from_config(cfg), AGENT_FIELDS[key])
    if key in HELPER_FIELDS:
        return getattr(HelperTextSettings.from_config(cfg), HELPER_FIELDS[key])
    if section == 'DBUS':
        return getattr(DBusPathCacheSettings.from_config(cfg), name.lower())
    return getattr(PROFILE[section].from_config(cfg), name.lower())


def sources(key):
    """(json, cli, env, overlay) values valid for *key*, as the profile holds them."""
    if key == 'DBUS.PROP_TOOL_ORDER':
        return ['gdbus'], ['dbus-send'], ['busctl'], ['busctl', 'gdbus']
    if isinstance(HISTORIC[key], list):
        return ['json-x', '-a'], ['cli-x'], ['env-x', '-b'], ['overlay-x']
    return {
        'DBUS.DEVICE_PATH_FMT': ('/j/%s/d_%s', '/c/%s/d_%s', '/e/%s/d_%s', '/o/%s/d_%s'),
        'DBUS.AGENT_MANAGER_PATH': ('/j', '/c', '/e', '/o'),
        'DBUS.AGENT_PATH': ('/j/agent', '/c/agent', '/e/agent', '/o/agent'),
        'DBUS.AGENT_CAPABILITY': ('DisplayOnly', 'KeyboardOnly', 'DisplayYesNo', 'KeyboardDisplay'),
        'DBUS.AGENT_IFACE': ('j.Agent1', 'c.Agent1', 'e.Agent1', 'o.Agent1'),
        'CMD.ENCODING': ('ascii', 'utf-8', 'iso8859-1', 'cp1252'),
        'CMD.DECODE_ERRORS': ('ignore', 'replace', 'backslashreplace', 'surrogateescape'),
        'STARTUP.RFKILL_SYSFS_DIR': ('/j/rfkill', '/c/rfkill', '/e/rfkill', '/o/rfkill'),
        'CONTROLLER.RFKILL_DEVICE': ('/j/rf', '/c/rf', '/e/rf', '/o/rf'),
    }.get(key, ('json text', 'cli text', 'env text', 'overlay text'))


def held(value):
    return tuple(value) if isinstance(value, list) else value


def flag(value):
    import json
    return json.dumps(value) if isinstance(value, list) else value


@pytest.fixture(autouse=True)
def environment():
    clean = {k: v for k, v in os.environ.items() if not k.startswith('ASHA_')}
    with patch.dict('os.environ', clean, clear=True):
        yield
    helper_text.reset()


@pytest.fixture
def reader_state():
    dbus_property.configure(paths=DBusPathCacheSettings())
    dbus_property.reset_cli_cache()
    yield
    dbus_property.configure(paths=DBusPathCacheSettings())
    dbus_property.reset_cli_cache()


# ------------------------------------------------------------------ registry
@pytest.mark.parametrize('key', KEYS)
def test_registry_default_is_the_old_literal_with_catalog_names(key):
    section, name = key.split('.')
    assert DEFAULTS[section][name] == HISTORIC[key]
    option = {o.key: o for o in configuration_options()}[key]
    assert option.default == HISTORIC[key]
    assert option.cli_flag == '--' + key.lower().replace('.', '-').replace('_', '-')
    assert option.env_name == 'ASHA_' + key.replace('.', '_')
    assert CONFIG_SCHEMA[key] == {'type': list if isinstance(HISTORIC[key], list) else str}
    assert profile_value(key, config()) == held(HISTORIC[key])


@pytest.mark.parametrize('key', KEYS)
def test_env_cli_json_precedence_and_session_overlay(key):
    section, name = key.split('.')
    json_value, cli_value, env_value, overlay_value = sources(key)
    option = {o.key: o for o in configuration_options()}[key]
    cfg = config({section: {name: json_value}})
    assert profile_value(key, cfg) == held(json_value)
    cfg = config({section: {name: json_value}}, [f'{option.cli_flag}={flag(cli_value)}'])
    assert profile_value(key, cfg) == held(cli_value)
    with patch.dict('os.environ', {option.env_name: flag(env_value)}):
        assert profile_value(key, cfg) == held(env_value)
    overlay = SessionConfig(cfg)
    overlay.set(key, overlay_value)
    assert profile_value(key, overlay) == held(overlay_value)
    parsed = vars(build_cli_parser().parse_args([f'{option.cli_flag}={flag(cli_value)}']))
    assert parsed[option.cli_flag[2:].replace('-', '_')] is not None


@pytest.mark.parametrize('key', KEYS)
def test_every_key_is_an_explicit_session_restart_construction_key(key):
    handler = ConfigChangeHandler(Mock(), Mock(), None)
    assert key in ConfigChangeHandler.CONSTRUCTION_KEYS
    assert handler.classify(key) == 'session_restart'


INVALID = [
    ({'STARTUP': {'SERVICE_STATUS_CMD': ['systemctl', 'x\0']}}, 'STARTUP.SERVICE_STATUS_CMD'),
    ({'STARTUP': {'SERVICE_STATUS_CMD': ['', 'x']}}, 'STARTUP.SERVICE_STATUS_CMD'),
    ({'STARTUP': {'SERVICE_START_CMD': []}}, 'STARTUP.SERVICE_START_CMD'),
    ({'STARTUP': {'RFKILL_UNBLOCK_CMD': []}}, 'STARTUP.RFKILL_UNBLOCK_CMD'),
    ({'STARTUP': {'RFKILL_SYSFS_DIR': ''}}, 'STARTUP.RFKILL_SYSFS_DIR'),
    ({'CONTROLLER': {'RFKILL_DEVICE': 'a\0b'}}, 'CONTROLLER.RFKILL_DEVICE'),
    ({'DBUS': {'AGENT_CAPABILITY': 'Keyboard'}}, 'DBUS.AGENT_CAPABILITY'),
    ({'DBUS': {'AGENT_PATH': '/'}}, 'DBUS.AGENT_PATH'),
    ({'DBUS': {'AGENT_PATH': '/org/bad-path'}}, 'DBUS.AGENT_PATH'),
    ({'DBUS': {'AGENT_MANAGER_PATH': 'org/bluez'}}, 'DBUS.AGENT_MANAGER_PATH'),
    ({'DBUS': {'AGENT_IFACE': 'Agent1'}}, 'DBUS.AGENT_IFACE'),
    ({'DBUS': {'AGENT_IFACE': 'org.freedesktop.DBus.Properties'}}, 'DBUS.AGENT_IFACE'),
    ({'DBUS': {'DEVICE_PATH_FMT': '/org/bluez/%s'}}, 'DBUS.DEVICE_PATH_FMT'),
    ({'DBUS': {'DEVICE_PATH_FMT': '/org/bluez/%s/dev-%s'}}, 'DBUS.DEVICE_PATH_FMT'),
    ({'DBUS': {'DEVICE_PATH_FMT': '/org/bluez/%d/dev_%s'}}, 'DBUS.DEVICE_PATH_FMT'),
    ({'DBUS': {'PROP_TOOL_ORDER': ['busctl', 'busctl']}}, 'DBUS.PROP_TOOL_ORDER'),
    ({'DBUS': {'PROP_TOOL_ORDER': ['qdbus']}}, 'DBUS.PROP_TOOL_ORDER'),
    ({'DBUS': {'PROP_BUSCTL_COMMAND': []}}, 'DBUS.PROP_BUSCTL_COMMAND'),
    ({'DBUS': {'PROP_DBUS_SEND_COMMAND': [' ']}}, 'DBUS.PROP_DBUS_SEND_COMMAND'),
    ({'DBUS': {'PROP_GDBUS_COMMAND': ['gdbus', 'a\0']}}, 'DBUS.PROP_GDBUS_COMMAND'),
    ({'CMD': {'ENCODING': 'nope'}}, 'CMD.ENCODING'),
    ({'CMD': {'ENCODING': 'base64'}}, 'CMD.ENCODING'),
    ({'CMD': {'DECODE_ERRORS': 'surrogatepass'}}, 'CMD.DECODE_ERRORS'),
    ({'GTK': {'APPLY_BUTTON_LABEL': 'a\0b'}}, 'GTK.APPLY_BUTTON_LABEL'),
    ({'GTK': {'GATT_APPLIED_TOOLTIP_HEADER': 'x\0'}}, 'GTK.GATT_APPLIED_TOOLTIP_HEADER'),
    ({'PARSER': {'ENCODING': 'utf-16'}}, 'PARSER.ENCODING'),
]


@pytest.mark.parametrize('data,key', INVALID)
def test_invalid_values_are_single_preflight_errors(data, key):
    errors = ConfigValidator.validate(config(data), CONFIG_SCHEMA)
    assert len(errors) == 1 and key in errors[0], errors


@pytest.mark.parametrize('data', [
    {'STARTUP': {'SERVICE_STATUS_CMD': [], 'SERVICE_START_CMD': []}},
    {'DBUS': {'PROP_TOOL_ORDER': []}},
    {'GTK': {'APPLY_BUTTON_LABEL': '', 'DEVICES_PREFIX': 'Geräte: '}},
    {'CMD': {'ENCODING': 'latin-1', 'DECODE_ERRORS': 'replace'}},
    {'DBUS': {'DEVICE_PATH_FMT': '/net/test/%s/node_%s', 'AGENT_PATH': '/net/test/agent0'}},
])
def test_documented_edge_values_are_accepted(data):
    assert ConfigValidator.validate(config(data), CONFIG_SCHEMA) == []


def test_invalid_value_stops_bootstrap_before_bluetooth_startup(tmp_path, capsys):
    from test_no_device_startup import invoke
    code = invoke(tmp_path, {'DBUS': {'AGENT_CAPABILITY': 'Keyboard'}, 'APP': {'PRIMARY_DEVICES': ['Aid']}})
    assert code == DEFAULTS['APP']['EXIT_CODE_CONFIG_ERROR']
    assert 'DBUS.AGENT_CAPABILITY' in capsys.readouterr().err


# ------------------------------------------------------------------ startup
def result(code=0, out='', err=''):
    return NS(returncode=code, stdout=out, stderr=err)


def test_configured_status_and_start_commands_run_unprivileged_with_c_locale():
    settings = StartupSettings(service_status_cmd=('svc', 'state', 'bt'), service_start_cmd=('svc', 'up', 'bt'))
    with patch.object(startup.subprocess, 'run', side_effect=[result(3, 'inactive'), result(0)]) as run:
        startup.ensure_bluetooth_service(Mock(), settings=settings)
    assert [c.args[0] for c in run.call_args_list] == [['svc', 'state', 'bt'], ['svc', 'up', 'bt']]
    assert all(c.kwargs['env']['LC_ALL'] == 'C' for c in run.call_args_list)
    assert all('encoding' not in c.kwargs and 'errors' not in c.kwargs for c in run.call_args_list)


def test_permission_error_reruns_the_configured_start_argv_under_the_fixed_sudo_prefix():
    settings = StartupSettings(service_start_cmd=('svc', 'up'))
    calls = [result(3, 'inactive'), result(1, err='Interactive authentication required'), result(0)]
    with patch.object(startup.subprocess, 'run', side_effect=calls) as run, \
            patch.object(startup.os, 'geteuid', return_value=1000):
        startup.ensure_bluetooth_service(Mock(), settings=settings)
    assert run.call_args_list[-1].args[0] == ['sudo', '--', 'svc', 'up']


def test_empty_status_command_skips_the_service_check_and_start():
    report = Mock()
    with patch.object(startup.subprocess, 'run') as run:
        startup.ensure_bluetooth_service(report, settings=StartupSettings(service_status_cmd=(), service_start_cmd=()))
    run.assert_not_called()
    assert 'STARTUP.SERVICE_STATUS_CMD is empty' in report.call_args.args[0]


def rfkill_dir(root, soft='1', hard='0'):
    entry = root / 'rfkill7'
    entry.mkdir(parents=True)
    for name, value in (('type', 'bluetooth'), ('name', 'hci9'), ('soft', soft), ('hard', hard)):
        (entry / name).write_text(value + '\n')
    return root


def test_configured_sysfs_dir_and_unblock_command_reach_prepare(tmp_path):
    root = rfkill_dir(tmp_path / 'class')
    settings = StartupSettings(rfkill_sysfs_dir=str(root), rfkill_unblock_cmd=('my-rfkill', 'on', 'bt'))
    with patch.object(startup, 'ensure_bluetooth_service'), \
            patch.object(startup, '_setup_if_authorized') as helper:
        startup.prepare_bluetooth_os(Mock(), settings=settings)
    assert startup.rfkill_state(str(root)) == [{'name': 'hci9', 'soft': True, 'hard': False}]
    assert helper.call_args.args[0] == ['my-rfkill', 'on', 'bt']


def test_hard_block_in_the_configured_dir_never_runs_the_unblock_command(tmp_path):
    root = rfkill_dir(tmp_path / 'class', hard='1')
    with patch.object(startup, '_setup_if_authorized') as helper, patch.object(startup, 'ensure_bluetooth_service'):
        with pytest.raises(startup.BluetoothStartupError, match='hardware-blocked'):
            startup.prepare_bluetooth_os(Mock(), settings=StartupSettings(rfkill_sysfs_dir=str(root)))
    helper.assert_not_called()


def test_startup_settings_capture_the_configured_commands_from_config():
    cfg = config({'STARTUP': {'SERVICE_STATUS_CMD': ['openrc-status', 'bluetooth'],
                              'SERVICE_START_CMD': ['rc-service', 'bluetooth', 'start']}})
    settings = StartupSettings.from_config(cfg)
    assert settings.service_status_cmd == ('openrc-status', 'bluetooth')
    assert settings.service_start_cmd == ('rc-service', 'bluetooth', 'start')


# ------------------------------------------------------------------ controller rfkill device
def test_configured_rfkill_device_reaches_the_default_kernel_transport(tmp_path):
    from asha_manager.bluetooth import controller, rfkill
    target = tmp_path / 'custom-rfkill'
    transport = controller._ControllerTransport(config(), ControllerSettings(rfkill_device=str(target)))
    device = transport._rfkill_factory(writable=False)
    assert isinstance(device, rfkill.KernelRfkill) and device.device_path == str(target)
    with pytest.raises(rfkill.RfkillUnavailable, match='custom-rfkill'):
        device.__enter__()
    assert rfkill.KernelRfkill().device_path == HISTORIC['CONTROLLER.RFKILL_DEVICE']


def test_controller_settings_from_config_carry_the_rfkill_device():
    cfg = config({'CONTROLLER': {'RFKILL_DEVICE': '/run/test/rfkill'}})
    assert ControllerSettings.from_config(cfg).rfkill_device == '/run/test/rfkill'


# ------------------------------------------------------------------ CLI property reader
def test_configured_tool_argv_prefixes_reach_every_builder():
    paths = DBusPathCacheSettings(prop_busctl_command=('my-busctl', '-q'), prop_dbus_send_command=('ds',),
                                  prop_gdbus_command=('flatpak-spawn', '--host', 'gdbus'))
    path = '/org/bluez/hci0/dev_0A_0B_0C_0D_0E_10'
    assert dbus_property._cmd_busctl_get_property(path, 'X', paths=paths)[:4] == ['my-busctl', '-q', '--system', 'get-property']
    assert dbus_property._cmd_busctl_call_get(path, 'X', paths=paths)[:4] == ['my-busctl', '-q', '--system', 'call']
    assert dbus_property._cmd_dbus_send(path, 'X', paths=paths)[:3] == ['ds', '--system', '--print-reply']
    assert dbus_property._cmd_gdbus(path, 'X', paths=paths)[:5] == ['flatpak-spawn', '--host', 'gdbus', 'call', '--system']


def test_tool_order_selects_and_orders_the_forms_and_probes_the_configured_executable(reader_state):
    paths = DBusPathCacheSettings(prop_tool_order=('gdbus', 'busctl'), prop_gdbus_command=('my-gdbus',))
    dbus_property.configure(paths=paths)
    assert [(t, tag) for t, tag, _ in dbus_property._configured_forms()] == [
        ('gdbus', 'get'), ('busctl', 'get-property'), ('busctl', 'call-get')]
    with patch.object(dbus_property.shutil, 'which', side_effect=lambda name: name if name == 'my-gdbus' else None) as which:
        assert dbus_property._resolve_tools() == [('gdbus', 'get')]
    assert sorted(c.args[0] for c in which.call_args_list) == ['busctl', 'my-gdbus']


def test_reader_runs_the_configured_first_tool_with_the_helper_codec(reader_state):
    dbus_property.configure(paths=DBusPathCacheSettings(prop_tool_order=('gdbus',), prop_gdbus_command=('g2',)))
    helper_text.configure(HelperTextSettings(encoding='latin-1', decode_errors='replace'))
    seen = []

    def runner(cmd, timeout):
        seen.append(cmd)
        return NS(returncode=0, stdout='(<true>,)\n', stderr='')
    with patch.object(dbus_property.shutil, 'which', return_value='/usr/bin/g2'):
        value = dbus_property.read_device_property_bool(MAC, 'ServicesResolved', runner=runner, adapters=['hci0'])
    assert value is True and seen[0][0] == 'g2'
    with patch.object(dbus_property.subprocess, 'run', return_value=NS(returncode=0, stdout='', stderr='')) as run:
        dbus_property._default_runner(['g2'], 1)
    assert run.call_args.kwargs['encoding'] == 'iso8859-1' and run.call_args.kwargs['errors'] == 'replace'


def test_empty_tool_order_disables_the_cli_reader(reader_state):
    dbus_property.configure(paths=DBusPathCacheSettings(prop_tool_order=()))
    runner = Mock()
    with patch.object(dbus_property.shutil, 'which', return_value='/bin/x'):
        assert dbus_property.read_device_property_bool(MAC, 'ServicesResolved', runner=runner, adapters=['hci0']) is None
    runner.assert_not_called()


def test_configure_invalidates_the_tool_cache_only_when_tools_change(reader_state):
    dbus_property._tools_available = [('busctl', 'get-property')]
    dbus_property.configure(paths=DBusPathCacheSettings(path_neg_ttl=3.0))
    assert dbus_property._tools_available == [('busctl', 'get-property')]
    dbus_property.configure(paths=DBusPathCacheSettings(prop_busctl_command=('b2',)))
    assert dbus_property._tools_available is None


def test_device_path_layout_builds_recognizes_and_extracts_adapters(reader_state):
    paths = DBusPathCacheSettings(device_path_fmt='/net/test/%s/node_%s')
    assert dbus_property.mac_to_object_path(MAC, 'hci3', paths=paths) == '/net/test/hci3/node_0A_0B_0C_0D_0E_10'
    assert dbus_property.mac_to_object_path(MAC) == '/org/bluez/hci0/dev_0A_0B_0C_0D_0E_10'
    # The recognizer reads quoted paths out of GetManagedObjects output (as the
    # former _RE_DEVICE_OBJECT_PATH did); the adapter regex reads bare paths.
    found = paths.device_path_regex.search("{'/net/test/hci3/node_0A_0B_0C_0D_0E_10': {...}}")
    assert found and found.group(1) == '/net/test/hci3/node_0A_0B_0C_0D_0E_10'
    assert not paths.device_path_regex.search("{'/org/bluez/hci3/dev_0A_0B_0C_0D_0E_10': {}}")
    assert paths.adapter_regex.match('/net/test/hci3/node_0A_0B_0C_0D_0E_10').group(1) == 'hci3'
    default = DBusPathCacheSettings()
    assert default.device_path_regex.search('"/org/bluez/hci0/dev_0A_0B_0C_0D_0E_10"').group(1) == PATH_DEFAULT
    assert default.adapter_regex.match('/org/bluez/hci1/dev_0A_0B_0C_0D_0E_10').group(1) == 'hci1'


def test_derived_regexes_are_not_keys_and_follow_capture():
    profile = DBusPathCacheSettings.from_config(config({'DBUS': {'DEVICE_PATH_FMT': '/x/%s/d_%s'}}))
    assert DBusPathCacheSettings.capture(profile) is profile
    assert 'DBUS.DEVICE_PATH_REGEX' not in CONFIG_SCHEMA and 'DBUS.ADAPTER_REGEX' not in CONFIG_SCHEMA
    assert profile.device_path_regex.search("'/x/hci0/d_0A_0B_0C_0D_0E_10'").group(1) == '/x/hci0/d_0A_0B_0C_0D_0E_10'


# ------------------------------------------------------------------ Agent1
def recording_dbus():
    """dbus stub whose service.method records the bound interface, as dbus-python does."""
    dbus = types.ModuleType('dbus')
    service = types.ModuleType('dbus.service')

    class DBusException(Exception):
        pass

    class Object:
        def __init__(self, bus=None, path=None):
            self.exported = (bus, path)

    def method(iface, **kwargs):
        def bind(function):
            function._dbus_interface = iface
            return function
        return bind
    service.Object, service.method = Object, method
    dbus.DBusException, dbus.service = DBusException, service
    return {'dbus': dbus, 'dbus.service': service}


@contextlib.contextmanager
def isolated_agent_module():
    """An isolated copy of bluetooth/agent.py over the recording dbus stub;
    sys.modules is restored on exit.  Shared by the `agent_module` fixtures."""
    with patch.dict(sys.modules, recording_dbus()):
        spec = importlib.util.spec_from_file_location('asha_manager.bluetooth._isolated_agent', ROOT / 'bluetooth/agent.py')
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        yield module


@pytest.fixture
def agent_module():
    with isolated_agent_module() as module:
        yield module


METHODS = ('Release', 'Cancel', 'RequestPinCode', 'RequestPasskey', 'RequestConfirmation',
           'RequestAuthorization', 'AuthorizeService', 'DisplayPasskey', 'DisplayPinCode')


def test_agent_methods_are_exported_under_the_configured_interface(agent_module):
    default = agent_module.LifecycleAgent
    assert default.INTERFACE == HISTORIC['DBUS.AGENT_IFACE']
    custom = agent_module.agent_class('test.fork.Agent9')
    assert custom.INTERFACE == 'test.fork.Agent9' and custom is not default
    assert {getattr(custom, name)._dbus_interface for name in METHODS} == {'test.fork.Agent9'}
    assert {getattr(default, name)._dbus_interface for name in METHODS} == {'org.bluez.Agent1'}
    assert agent_module.agent_class('test.fork.Agent9') is custom
    assert default.for_interface('test.fork.Agent9') is custom
    agent = custom('bus', '/x/agent', Mock(), Mock())
    assert agent.exported == ('bus', '/x/agent')
    with pytest.raises(agent_module.PolicyUnavailable):
        agent.RequestPinCode('/dev')


@contextlib.contextmanager
def isolated_native_backend():
    """An isolated copy of bluetooth/backend/dbus.py over the recording dbus
    stub; sys.modules is restored on exit.  Shared by the `native` fixtures."""
    with patch.dict(sys.modules):
        _install_dbus_stub()
        spec = importlib.util.spec_from_file_location(
            'asha_manager.bluetooth.backend._isolated_native', ROOT / 'bluetooth/backend/dbus.py')
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        yield module


@pytest.fixture
def native():
    with isolated_native_backend() as module:
        yield module


def registering(native, data):
    iface = native.BluezDBusInterface(config({'DBUS': {'AGENT': True, **data}}), Mock())
    iface.bus = Mock()
    iface.bus.get_name_owner.return_value = ':1.7'
    iface._begin_call = Mock()
    return iface


def test_register_and_unregister_use_the_captured_agent_profile(native):
    data = {'AGENT_PATH': '/net/test/agent0', 'AGENT_CAPABILITY': 'DisplayYesNo', 'AGENT_MANAGER_PATH': '/net/test'}
    iface = registering(native, data)
    iface._lifecycle_agent = Mock()
    with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late read')):
        iface.begin_register_lifecycle_agent(Mock())
        iface._agent_registered, iface._agent_owner = True, ':1.7'
        iface.begin_unregister_lifecycle_agent(Mock())
    assert [c.args[1] for c in iface.bus.get_object.call_args_list] == ['/net/test', '/net/test']
    register, unregister = iface._begin_call.call_args_list
    assert register.args[2] == 'RegisterAgent' and list(register.args[3]) == ['/net/test/agent0', 'DisplayYesNo']
    assert unregister.args[2] == 'UnregisterAgent' and list(unregister.args[3]) == ['/net/test/agent0']


def test_export_uses_the_configured_path_and_swaps_the_class_for_another_interface(native):
    exported = []

    class Custom:
        def __init__(self, bus, path, logger, released):
            exported.append(('custom', path))

    class Default:
        INTERFACE = HISTORIC['DBUS.AGENT_IFACE']
        for_interface = staticmethod(lambda iface: Custom if iface == 'test.Agent9' else None)

        def __init__(self, bus, path, logger, released):
            exported.append(('default', path))
    for data, expected in (({'AGENT_PATH': '/a/b'}, ('default', '/a/b')),
                           ({'AGENT_PATH': '/c/d', 'AGENT_IFACE': 'test.Agent9'}, ('custom', '/c/d'))):
        iface = registering(native, data)
        iface._lifecycle_agent = None
        with patch.dict(sys.modules, {'asha_manager.bluetooth.agent': NS(LifecycleAgent=Default)}):
            iface.begin_register_lifecycle_agent(Mock())
        assert exported[-1] == expected


def test_new_instances_fall_back_to_registry_agent_defaults(native):
    bare = native.BluezDBusInterface.__new__(native.BluezDBusInterface)
    assert bare._agent_settings == AgentRegistrationSettings()


def test_invalid_agent_profile_stops_the_native_backend_before_the_bus(native):
    from _bluez_stub import _StubSystemBus
    before = len(_StubSystemBus.sysbus_calls)
    with pytest.raises(ValueError, match='DBUS.AGENT_PATH'):
        native.BluezDBusInterface(config({'DBUS': {'AGENT': True, 'AGENT_PATH': 'relative'}}), Mock())
    assert len(_StubSystemBus.sysbus_calls) == before


# ------------------------------------------------------------------ helper-command codec
def test_helper_codec_defaults_leave_subprocess_calls_unchanged():
    assert HelperTextSettings().popen_kwargs() == {} and helper_text.current() == HelperTextSettings()
    assert HelperTextSettings(encoding='latin-1').popen_kwargs() == {'encoding': 'iso8859-1'}
    assert HelperTextSettings(decode_errors='ignore').popen_kwargs() == {'errors': 'ignore'}


def test_configure_accepts_only_a_validated_snapshot():
    with pytest.raises(TypeError):
        helper_text.configure(config({'CMD': {'ENCODING': 'ascii'}}))
    snapshot = HelperTextSettings(encoding='ascii')
    assert helper_text.configure(snapshot) is snapshot and helper_text.current() is snapshot
    helper_text.reset()
    assert helper_text.current() == HelperTextSettings()


def test_cached_commands_decode_with_the_published_codec():
    helper_text.configure(HelperTextSettings(encoding='latin-1', decode_errors='replace'))
    with patch.object(subprocess_cache.subprocess, 'run', return_value=NS(returncode=0, stdout='ok\n')) as run:
        subprocess_cache.cached_cmd(['codec-probe', 'x'], ttl=0)
    assert run.call_args.kwargs['encoding'] == 'iso8859-1' and run.call_args.kwargs['errors'] == 'replace'


def test_startup_helpers_decode_with_the_published_codec():
    helper_text.configure(HelperTextSettings(encoding='utf-8', decode_errors='backslashreplace'))
    with patch.object(startup.subprocess, 'run', return_value=result(0, 'active')) as run:
        startup.ensure_bluetooth_service(Mock(), settings=StartupSettings())
    assert run.call_args.kwargs['encoding'] == 'utf-8' and run.call_args.kwargs['errors'] == 'backslashreplace'


HELPER_SITES = ('process/subprocess_cache.py', 'bluetooth/connector.py', 'bluetooth/bluetoothctl/pool.py',
                'process/asha.py', 'bluetooth/asha_monitor.py', 'bluetooth/startup.py',
                'bluetooth/controller.py', 'bluetooth/dbus_property.py')


@pytest.mark.parametrize('module', HELPER_SITES)
def test_every_one_shot_text_helper_passes_the_published_codec(module):
    tree = ast.parse((ROOT / module).read_text())
    # subprocess.run/Popen, or the controller's injectable self._runner seam.
    calls = [n for n in ast.walk(tree) if isinstance(n, ast.Call) and any(k.arg == 'text' for k in n.keywords)
             and (getattr(n.func, 'attr', '') == '_runner'
                  or (getattr(n.func, 'attr', '') in ('run', 'Popen')
                      and getattr(getattr(n.func, 'value', None), 'id', '') == 'subprocess'))]
    assert calls, module
    for call in calls:
        assert any(k.arg is None and 'popen_kwargs' in ast.unparse(k.value) for k in call.keywords), (module, call.lineno)


def test_bootstrap_publishes_the_codec_before_enable_bluetooth():
    source = (ROOT / 'app/wiring.py').read_text()
    assert source.index('helper_text.configure(HelperTextSettings.from_config(config))') < source.index(
        'if session_modes.enable_bluetooth:')


# ------------------------------------------------------------------ ASHA readiness codec
def readiness_owner(data):
    from test_configuration_rewiring import bootstrap_settings, force_fields
    from asha_manager.process import asha
    cfg = config(data)
    settings = bootstrap_settings('process_settings', cfg)
    force_fields(settings, use_pty=False)
    owner = asha.AshaProcessManager(settings, Mock())
    owner.is_running = Mock(return_value=False)
    owner._auto_build = Mock(return_value=True)
    owner._get_target_path = Mock(return_value='/fake/asha')
    owner.terminate = Mock()
    return owner


def run_readiness(owner, chunks):
    from test_asha_startup_readiness_profile import start
    return start(owner, chunks)


def test_readiness_marker_split_inside_a_multibyte_character_is_reassembled():
    owner = readiness_owner({'ASHA': {'STARTUP_READY_MARKER': 'Bereit ✓', 'STARTUP_READY_TIMEOUT': .5}})
    marker = 'Bereit ✓'.encode()
    result, proc, elapsed, *_ = run_readiness(owner, [marker[:-2], marker[-2:]])
    assert result == (42, proc, 17, False)
    # Found, not a timeout that proceeds anyway (which returns the same tuple).
    owner.logger.asha.assert_any_call('ASHA ready marker detected')
    assert elapsed < .5
    owner.terminate.assert_not_called()


def test_readiness_reader_uses_the_configured_parser_encoding():
    owner = readiness_owner({'ASHA': {'STARTUP_READY_MARKER': 'prêt', 'STARTUP_READY_TIMEOUT': .5},
                             'PARSER': {'ENCODING': 'latin-1'}})
    assert AshaStartupReadinessSettings.capture(owner.settings).parser_encoding == 'iso8859-1'
    result, proc, elapsed, *_ = run_readiness(owner, ['prêt'.encode('latin-1')])
    assert result == (42, proc, 17, False)
    owner.logger.asha.assert_any_call('ASHA ready marker detected')
    assert elapsed < .5


def test_strict_readiness_decode_error_fails_startup_and_terminates_the_child():
    owner = readiness_owner({'ASHA': {'STARTUP_READY_MARKER': 'READY', 'STARTUP_READY_TIMEOUT': .5},
                             'PARSER': {'DECODE_ERRORS': 'strict'}})
    result, *_ = run_readiness(owner, [b'\xff\xfe'])
    assert result is None
    owner.terminate.assert_called()


def test_readiness_profile_reads_the_parser_keys():
    cfg = config({'PARSER': {'ENCODING': 'ascii', 'DECODE_ERRORS': 'replace'}})
    profile = AshaStartupReadinessSettings.from_config(cfg)
    assert (profile.parser_encoding, profile.parser_decode_errors) == ('ascii', 'replace')
    assert set(AshaStartupReadinessSettings.PARSER_KEYS) == {'parser_encoding', 'parser_decode_errors'}
    assert not set(AshaStartupReadinessSettings.PARSER_KEYS) & set(AshaStartupReadinessSettings.CONFIG_KEYS)


# ------------------------------------------------------------------ monitor raw-output mirror
def test_raw_output_mirror_uses_the_parser_encoding_and_never_raises():
    from test_asha_reader_profile import make
    _, settings, owner = make({'PARSER': {'ENCODING': 'latin-1'}})
    assert owner._raw_encoding in ('latin-1', 'iso8859-1')
    owner.logger = Mock()
    owner._raw_line_buf = ''
    owner._log_raw(b'caf\xe9\n')
    owner.logger.info.assert_called_with('[SINK-OUTPUT] %s', 'café')
    from asha_manager.bluetooth.asha_monitor import AshaMonitor
    bare = AshaMonitor.__new__(AshaMonitor)
    bare.logger, bare._raw_line_buf = Mock(), ''
    bare._log_raw(b'caf\xe9\n')  # registry utf-8 with the fixed replace policy
    bare.logger.info.assert_called_with('[SINK-OUTPUT] %s', 'caf\ufffd')


# ------------------------------------------------------------------ GTK text
TEXTS = {key.split('.')[1].lower(): f'custom {n}' for n, key in enumerate(k for k in KEYS if k.startswith('GTK.'))}


def gtk_ui(cfg):
    from test_gtk_layout_profile import build
    return build(cfg, None)


def test_configured_texts_reach_the_real_widget_calls():
    from asha_manager.gui import gtk_manager as module
    cfg = config({'GTK': {name.upper(): text for name, text in TEXTS.items()}})
    gtk = Mock()
    gtk.Orientation.VERTICAL, gtk.Orientation.HORIZONTAL = 1, 2
    with patch.object(module, 'Gtk', gtk, create=True), patch.object(module, 'GLib', Mock(), create=True):
        ui = gtk_ui(cfg)
        cfg._loader._file_data['GTK'].update({name.upper(): 'mutated' for name in TEXTS})
        ui._create_window()
    buttons = [c.kwargs.get('label') for c in gtk.Button.call_args_list]
    labels = [c.kwargs.get('label') for c in gtk.Label.call_args_list]
    for name in ('restart_button_label', 'apply_button_label', 'reset_button_label', 'gatt_trigger_label'):
        assert TEXTS[name] in buttons, name
    for name in ('devices_none_text', 'latency_heading', 'gatt_volume_heading'):
        assert TEXTS[name] in labels, name
    gtk.Button.return_value.set_tooltip_text.assert_any_call(TEXTS['reset_button_tooltip'])
    for name, text in TEXTS.items():
        assert ui._text(name) == text


def test_device_list_uses_the_configured_prefix_and_empty_text():
    from asha_manager.gui import gtk_manager as module
    cfg = config({'GTK': {'DEVICES_PREFIX': 'Geräte: ', 'DEVICES_NONE_TEXT': 'Keine Geräte'}})
    with patch.object(module, 'Gtk', Mock(), create=True), patch.object(module, 'GLib', Mock(), create=True) as glib:
        ui = gtk_ui(cfg)
        ui._refresh_gatt_readiness = Mock()
        ui._stop_requested = False
        ui._device_list = Mock()
        glib.idle_add.side_effect = lambda fn, *a: fn(*a)
        ui.device_manager.list_connected.return_value = [('m', 'Left', 'primary')]
        ui._update_device_list()
        ui.device_manager.list_connected.return_value = []
        ui._update_device_list()
    texts = [c.args[0] for c in ui._device_list.set_text.call_args_list]
    assert texts == ['Geräte: Left (primary)', 'Keine Geräte']


def test_instances_without_init_fall_back_to_registry_texts():
    from asha_manager.gui.gtk_manager import GtkUIManager
    bare = GtkUIManager.__new__(GtkUIManager)
    for key in KEYS:
        if key.startswith('GTK.'):
            assert bare._text(key.split('.')[1].lower()) == HISTORIC[key]


# ------------------------------------------------------------------ JSON files
JSON_OPENS = ('config/config_save.py', 'config/session_config.py', 'app/wiring.py', 'core/lock.py')


@pytest.mark.parametrize('module', JSON_OPENS)
def test_json_state_and_config_files_are_opened_with_an_explicit_codec(module):
    # The codec was first pinned to utf-8 and is now configurable
    # (APP.CONFIG_ENCODING / LOCK.STATE_ENCODING, both defaulting to utf-8). Every
    # text-mode open still names a codec, never the locale default, and no literal.
    tree = ast.parse((ROOT / module).read_text())
    opens = [n for n in ast.walk(tree) if isinstance(n, ast.Call) and getattr(n.func, 'id', '') == 'open']
    assert opens
    for call in opens:
        mode = ast.literal_eval(call.args[1]) if len(call.args) > 1 else 'r'
        if 'b' not in mode:
            codec = [k.value for k in call.keywords if k.arg == 'encoding']
            assert codec and not isinstance(codec[0], ast.Constant), (module, call.lineno)


def test_non_ascii_config_file_loads_under_an_ascii_locale(tmp_path, monkeypatch):
    import json
    import locale
    from asha_manager.config import session_config
    path = tmp_path / 'config.json'
    path.write_text(json.dumps({'APP': {'PRIMARY_DEVICES': ['Hörgerät']}}, ensure_ascii=False), encoding='utf-8')
    monkeypatch.setattr(locale, 'getpreferredencoding', lambda *a: 'ascii')
    monkeypatch.setattr(locale, 'getencoding', lambda: 'ascii', raising=False)
    with open(path, 'r', encoding='utf-8') as handle:
        assert json.load(handle)['APP']['PRIMARY_DEVICES'] == ['Hörgerät']
    # Saves use APP.CONFIG_ENCODING, whose default is utf-8.
    assert 'encoding=encoding' in (ROOT / 'config/session_config.py').read_text()
    assert DEFAULTS['APP']['CONFIG_ENCODING'] == 'utf-8' 
    assert session_config is not None


# ------------------------------------------------------------------ no literal left
@pytest.mark.parametrize('module,literals', [
    ('bluetooth/startup.py', ('"/sys/class/rfkill"', '"is-active"', '"bluetooth.service"', '"unblock"', '"--no-ask-password"')),
    ('bluetooth/rfkill.py', ('"/dev/rfkill"', "'/dev/rfkill'")),
    ('bluetooth/backend/dbus.py', ('"/org/asha_manager/agent"', '"NoInputNoOutput"', '"/org/bluez"')),
    ('bluetooth/agent.py', ("'org.bluez.Agent1'", '"org.bluez.Agent1"')),
    ('bluetooth/dbus_property.py', ('"/org/bluez/%s', "'/org/bluez/%s", 'r"/org/bluez/(')),
    ('gui/gtk_manager.py', tuple(repr(HISTORIC[k]) for k in KEYS if k.startswith('GTK.'))),
])
def test_no_replaced_literal_remains_in_its_consumer(module, literals):
    source = (ROOT / module).read_text()
    assert [literal for literal in literals if literal in source] == []

