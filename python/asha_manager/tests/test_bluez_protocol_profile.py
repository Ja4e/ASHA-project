"""BlueZ D-Bus object-model protocol profile.

The native backend runs over the recording dbus stub, controller recovery and
the CLI property reader over fake command runners. No bus, Bluetooth, radio
or real command is used.
"""
from asha_manager.config.keymap import rewrite_message
import ast
import importlib.util
import json
import os
import sys
from dataclasses import FrozenInstanceError
from types import SimpleNamespace as NS
from unittest.mock import Mock, patch

import pytest

from asha_manager.bluetooth import dbus_property
from asha_manager.bluetooth.controller import _ControllerTransport
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import (BluezProtocolSettings, ControllerSettings,
                                          DBusDiagnosticSettings)
from asha_manager.core.events import BackendRestartRequired
from test_configuration_rewiring import ROOT, config
from test_no_device_startup import invoke
from _bluez_stub import _StubSystemBus, _install_dbus_stub

NEW_KEYS = ('DBUS.DEVICE_IFACE', 'DBUS.GATT_SERVICE_IFACE', 'DBUS.GATT_CHAR_IFACE',
            'DBUS.OBJECT_MANAGER_IFACE', 'DBUS.UUID_BASE_FMT', 'DBUS.SHORT_UUID_PATTERN')
NAMES = {'SERVICE_NAME': 'test.bluez', 'DEVICE_IFACE': 'test.Device9', 'ADAPTER_IFACE': 'test.Adapter9',
         'GATT_SERVICE_IFACE': 'test.Service9', 'GATT_CHAR_IFACE': 'test.Char9',
         'OBJECT_MANAGER_IFACE': 'test.Manager9', 'PROPERTIES_IFACE': 'test.Props9'}
DEFAULT_NAMES = (DEFAULTS['DBUS']['DEVICE_IFACE'], DEFAULTS['DBUS']['GATT_SERVICE_IFACE'],
                 DEFAULTS['DBUS']['GATT_CHAR_IFACE'])
CUSTOM_NAMES = (NAMES['DEVICE_IFACE'], NAMES['GATT_SERVICE_IFACE'], NAMES['GATT_CHAR_IFACE'])
MAC = 'AA:BB:CC:DD:EE:FF'
ASHA = '0000fdf0-0000-1000-8000-00805f9b34fb'
CHAR = '/device/service/char'
LATE = AssertionError('late configuration read')


@pytest.fixture(autouse=True)
def environment():
    clean = {k: v for k, v in os.environ.items() if not k.startswith('ASHA_')}
    with patch.dict('os.environ', clean, clear=True):
        yield


@pytest.fixture
def native():
    """Isolated copy of the native backend over the recording dbus stub."""
    with patch.dict(sys.modules):
        _install_dbus_stub()
        spec = importlib.util.spec_from_file_location(
            'asha_manager.bluetooth.backend._protocol_test', ROOT / 'bluetooth/backend/dbus.py')
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        yield module


@pytest.fixture
def reader():
    """The CLI property reader with its module state restored afterwards."""
    saved = (dbus_property._PROTOCOL, dbus_property._diagnostics)
    dbus_property.reset_cli_cache()
    try:
        yield dbus_property
    finally:
        dbus_property._PROTOCOL, dbus_property._diagnostics = saved
        dbus_property.reset_cli_cache()


def dbus_config(**values):
    return config({'DBUS': dict(values, AGENT=True)})


def tree(names, uuid=ASHA, service_device='/device'):
    device, service, char = names
    return {'/device': {device: {'Address': MAC}},
            '/device/service': {service: {'Device': service_device}},
            CHAR: {char: {'Service': '/device/service', 'UUID': uuid}}}


def resolve(iface, objects, uuid=ASHA):
    iface.device_manager = Mock()
    iface.device_manager.GetManagedObjects.return_value = objects
    return iface.resolve_characteristic_path(MAC, uuid)


# ------------------------------------------------------------------ profile
def test_defaults_come_from_the_registry_and_the_profile_is_frozen():
    profile = BluezProtocolSettings.from_config(config())
    for name, key in BluezProtocolSettings.CONFIG_KEYS.items():
        section, option = key.split('.')
        assert getattr(profile, name) == DEFAULTS[section][option]
    assert profile.short_uuid_regex.pattern == DEFAULTS['DBUS']['SHORT_UUID_PATTERN']
    assert profile == BluezProtocolSettings()
    with pytest.raises(FrozenInstanceError):
        profile.device_iface = 'x.Y'
    assert BluezProtocolSettings.capture(profile) is profile
    carried = BluezProtocolSettings.capture(NS(device_iface='test.Device9'))
    assert carried.device_iface == 'test.Device9' and carried.service_name == DEFAULTS['DBUS']['SERVICE_NAME']


PRECEDENCE = [
    ('DBUS.DEVICE_IFACE', 'device_iface', ('j.Device1', 'c.Device1', 'e.Device1')),
    ('DBUS.GATT_SERVICE_IFACE', 'gatt_service_iface', ('j.Service1', 'c.Service1', 'e.Service1')),
    ('DBUS.GATT_CHAR_IFACE', 'gatt_char_iface', ('j.Char1', 'c.Char1', 'e.Char1')),
    ('DBUS.OBJECT_MANAGER_IFACE', 'object_manager_iface', ('j.Manager1', 'c.Manager1', 'e.Manager1')),
    ('DBUS.UUID_BASE_FMT', 'uuid_base_fmt', ('0000%s-0000-1000-8000-00805f9b34fa',
                                              '0000%s-0000-1000-8000-00805f9b34fc',
                                              '0000%s-0000-1000-8000-00805f9b34fd')),
    ('DBUS.SHORT_UUID_PATTERN', 'short_uuid_pattern', ('^[0-9a-f]{4}$', '^fd[0-9a-f]{2}$', '^(?!)')),
]


@pytest.mark.parametrize('key,field,values', PRECEDENCE, ids=[row[0] for row in PRECEDENCE])
def test_env_cli_json_precedence_reaches_the_captured_profile(key, field, values):
    section, name = key.split('.')
    json_value, cli_value, env_value = values
    data = {section: {name: json_value}}
    argv = ['--' + key.lower().replace('.', '-').replace('_', '-') + '=' + cli_value]
    assert getattr(BluezProtocolSettings.from_config(config(data)), field) == json_value
    assert getattr(BluezProtocolSettings.from_config(config(data, argv)), field) == cli_value
    with patch.dict('os.environ', {'ASHA_' + key.replace('.', '_'): env_value}):
        assert getattr(BluezProtocolSettings.from_config(config(data, argv)), field) == env_value


# ------------------------------------------------------------------ native backend
def test_native_backend_captures_one_profile_for_every_interface_name(native):
    iface = native.BluezDBusInterface(dbus_config(**NAMES), Mock())
    assert iface._protocol == BluezProtocolSettings(**{k.lower(): v for k, v in NAMES.items()})
    for short in ('device', 'adapter', 'gatt_service', 'gatt_char', 'object_manager', 'properties'):
        assert iface._iface(short) == NAMES[short.upper() + '_IFACE']
    assert iface._service_name == 'test.bluez'


def test_native_resolution_uses_the_configured_device_service_and_char_names(native):
    custom = native.BluezDBusInterface(dbus_config(**NAMES), Mock())
    default = native.BluezDBusInterface(dbus_config(), Mock())
    assert resolve(custom, tree(CUSTOM_NAMES)) == CHAR
    assert resolve(custom, tree(DEFAULT_NAMES)) is None
    assert resolve(default, tree(DEFAULT_NAMES)) == CHAR
    assert resolve(default, tree(CUSTOM_NAMES)) is None


def test_native_ownership_check_reads_the_configured_service_interface(native):
    custom = native.BluezDBusInterface(dbus_config(**NAMES), Mock())
    default = native.BluezDBusInterface(dbus_config(), Mock())
    foreign = tree(CUSTOM_NAMES, service_device='/other')
    # Only the configured service interface can prove the service belongs elsewhere.
    assert resolve(custom, foreign) is None
    objects = tree(DEFAULT_NAMES)
    objects['/device/service'] = {NAMES['GATT_SERVICE_IFACE']: {'Device': '/other'}}
    assert resolve(default, objects) == CHAR


def test_native_short_uuid_expansion_uses_the_configured_base(native):
    base = '0000%s-1111-2222-3333-444455556666'
    custom = native.BluezDBusInterface(dbus_config(UUID_BASE_FMT=base), Mock())
    default = native.BluezDBusInterface(dbus_config(), Mock())
    objects = tree(DEFAULT_NAMES, uuid=base % 'fdf0')
    assert resolve(custom, objects, 'fdf0') == CHAR
    assert resolve(default, objects, 'fdf0') is None
    assert resolve(default, tree(DEFAULT_NAMES), 'fdf0') == CHAR


def test_native_32_bit_expansion_needs_a_matching_pattern_and_base(native):
    data = dict(SHORT_UUID_PATTERN='^[0-9a-f]{8}$', UUID_BASE_FMT='%s-0000-1000-8000-00805f9b34fb')
    custom = native.BluezDBusInterface(dbus_config(**data), Mock())
    default = native.BluezDBusInterface(dbus_config(), Mock())
    objects = tree(DEFAULT_NAMES, uuid='abcd1234-0000-1000-8000-00805f9b34fb')
    assert resolve(custom, objects, 'abcd1234') == CHAR
    assert resolve(default, objects, 'abcd1234') is None
    assert resolve(custom, tree(DEFAULT_NAMES), 'fdf0') is None  # 16-bit forms are no longer expanded


def test_native_initialization_and_adapter_reads_use_the_captured_names(native):
    iface = native.BluezDBusInterface(dbus_config(**NAMES), Mock())
    iface.bus = Mock()
    iface._mainloop = None
    iface._get_adapter = Mock(return_value='adapter-object')
    wrapped = Mock()
    iface._trace_iface = Mock(side_effect=lambda obj, name: (wrapped if name == 'test.Props9' else (obj, name)))
    with patch.object(ConfigResolver, 'get', side_effect=LATE):
        iface.initialize_bluez()
        iface._adapter_properties()
    iface.bus.get_object.assert_called_once_with('test.bluez', '/')
    assert iface.device_manager == (iface.bus.get_object.return_value, 'test.Manager9')
    wrapped.GetAll.assert_called_once_with('test.Adapter9', timeout=iface._op_settings.adapter_property_timeout)


def test_invalid_profile_is_rejected_before_the_system_bus_is_created(native):
    before = len(_StubSystemBus.sysbus_calls)
    with pytest.raises(ValueError, match='must name different interfaces'):
        native.BluezDBusInterface(dbus_config(GATT_CHAR_IFACE=DEFAULTS['DBUS']['GATT_SERVICE_IFACE']), Mock())
    assert len(_StubSystemBus.sysbus_calls) == before


def test_new_instances_fall_back_to_registry_defaults_only(native):
    bare = native.BluezDBusInterface.__new__(native.BluezDBusInterface)
    assert bare._iface('device') == DEFAULTS['DBUS']['DEVICE_IFACE']
    assert bare._iface('gatt_char') == DEFAULTS['DBUS']['GATT_CHAR_IFACE']
    variants = native.BluezDBusInterface._uuid_variants('FDF0')
    assert variants == ('fdf0', DEFAULTS['DBUS']['UUID_BASE_FMT'] % 'fdf0')


# ------------------------------------------------------------------ controller recovery
def transport(dbus=None, runner=None):
    cfg = config({'APP': {'PRIMARY_DEVICES': ['Left']}, 'DBUS': dbus or {}})
    return _ControllerTransport(cfg, ControllerSettings(), runner=runner or Mock(side_effect=LATE))


def reply(signature, data):
    return NS(stdout=json.dumps({'type': signature, 'data': [data]}))


def test_controller_adapter_read_uses_configured_service_properties_and_adapter_names():
    runner = Mock(return_value=reply('a{sv}', {'Powered': {'type': 'b', 'data': True}}))
    owner = transport(NAMES, runner)
    assert owner._adapter_properties() == (True, 'on')
    argv = runner.call_args.args[0]
    assert argv[-7:] == ['call', 'test.bluez', DEFAULTS['DBUS']['ADAPTER_PATH'], 'test.Props9',
                         'GetAll', 's', 'test.Adapter9']


def test_controller_primary_check_uses_configured_object_manager_and_device_names():
    adapter = DEFAULTS['DBUS']['ADAPTER_PATH']
    props = {'Connected': {'type': 'b', 'data': True}, 'Name': {'type': 's', 'data': 'Left aid'}}
    runner = Mock(return_value=reply('a{oa{sa{sv}}}', {adapter: {}, '/dev': {'test.Device9': props}}))
    owner = transport(NAMES, runner)
    assert owner.primary_connected() is True
    assert runner.call_args.args[0][-5:] == ['call', 'test.bluez', '/', 'test.Manager9', 'GetManagedObjects']
    runner.return_value = reply('a{oa{sa{sv}}}', {adapter: {}, '/dev': {DEFAULTS['DBUS']['DEVICE_IFACE']: props}})
    assert owner.primary_connected() is False  # the default-named interface is not the configured one


def test_controller_rejects_an_invalid_profile_before_any_command():
    runner = Mock()
    with pytest.raises(ValueError, match='DBUS.OBJECT_MANAGER_IFACE must be a valid D-Bus interface name'):
        transport({'OBJECT_MANAGER_IFACE': 'ObjectManager'}, runner)
    runner.assert_not_called()


def test_controller_uses_the_configured_properties_name_for_bluez_and_the_gnome_one_for_gnome():
    # GNOME's Properties interface is CONTROLLER.GNOME_PROPERTIES_IFACE,
    # captured into PROPERTIES by the transport (the one PROPERTIES assignment).
    tree_ = ast.parse((ROOT / 'bluetooth/controller.py').read_text())
    uses = {}
    for cls in (n for n in tree_.body if isinstance(n, ast.ClassDef)):
        for node in ast.walk(cls):
            if isinstance(node, ast.Attribute) and isinstance(node.value, ast.Name) and node.value.id == 'self' \
                    and node.attr in ('PROPERTIES', 'properties_iface'):
                uses.setdefault(cls.name, []).append(node.attr)
    assert uses == {'_ControllerTransport': ['PROPERTIES', 'properties_iface', 'properties_iface', 'properties_iface'],
                    'GnomeControllerTransport': ['PROPERTIES']}


# ------------------------------------------------------------------ CLI property reader
def test_reader_builders_use_the_published_profile(reader):
    profile = BluezProtocolSettings(**{k.lower(): v for k, v in NAMES.items()})
    reader.configure(protocol=profile)
    assert reader._cmd_busctl_get_property('/p', 'Connected') == [
        'busctl', '--system', 'get-property', 'test.bluez', '/p', 'test.Device9', 'Connected']
    assert reader._cmd_busctl_call_get('/p', 'Connected')[4:9] == ['/p', 'test.Props9', 'Get', 'ss', 'test.Device9']
    assert reader._cmd_dbus_send('/p', 'Connected')[3:] == [
        '--dest=test.bluez', '/p', 'test.Props9.Get', 'string:test.Device9', 'string:Connected']
    assert reader._cmd_gdbus('/p', 'Connected')[4:] == [
        'test.bluez', '--object-path', '/p', '--method', 'test.Props9.Get', 'test.Device9', 'Connected']


def test_reader_parses_managed_objects_with_the_configured_device_interface(reader):
    text = '"/org/bluez/hci0/dev_X" 1 "test.Device9" 1 "Address" s "AA:BB:CC:DD:EE:FF"'
    assert reader.parse_managed_objects_devices(text) == {}
    reader.configure(protocol=BluezProtocolSettings(device_iface='test.Device9'))
    assert reader.parse_managed_objects_devices(text) == {'/org/bluez/hci0/dev_X': MAC}
    assert reader.parse_managed_objects_devices(text, DEFAULTS['DBUS']['DEVICE_IFACE']) == {}


def test_reader_object_manager_query_uses_the_configured_names(reader):
    reader.configure(protocol=BluezProtocolSettings(service_name='test.bluez',
                                                    object_manager_iface='test.Manager9',
                                                    device_iface='test.Device9'))
    out = '"/org/bluez/hci0/dev_Y" 1 "test.Device9" 1 "Address" s "AA:BB:CC:DD:EE:FF"'
    run = Mock(return_value=NS(stdout=out, stderr='', returncode=0))
    with patch.object(reader.shutil, 'which', side_effect=lambda tool: tool == 'busctl'):
        assert reader._resolve_device_path_macinput(MAC, 'Connected', 1.0, None, run) == '/org/bluez/hci0/dev_Y'
    assert run.call_args.args[0] == ['busctl', '--system', 'call', 'test.bluez', '/', 'test.Manager9',
                                     'GetManagedObjects']


def test_one_read_keeps_one_protocol_snapshot(reader):
    reader.configure(protocol=BluezProtocolSettings(device_iface='test.Device9'))
    commands = []

    def run(cmd, timeout):
        commands.append(cmd)
        # A publication during the read must not reach its later commands.
        reader._PROTOCOL = BluezProtocolSettings(device_iface='late.Device9')
        return NS(stdout='', stderr='unavailable', returncode=1)
    with patch.object(reader.shutil, 'which', side_effect=lambda tool: tool == 'busctl'):
        assert reader.read_device_property_bool(MAC, 'Connected', runner=run, adapters=['hci0']) is None
    device_names = {cmd[cmd.index('Connected') - 1] for cmd in commands if 'Connected' in cmd}
    assert device_names == {'test.Device9'} and len(commands) >= 2


def test_reader_legacy_names_are_merged_and_validated_before_any_state_changes(reader):
    diagnostics = DBusDiagnosticSettings(address_parse_window=99, path_log_device_limit=3)
    before = reader._PROTOCOL
    with pytest.raises(ValueError, match='must name different interfaces'):
        reader.configure(diagnostics=diagnostics, device_iface=DEFAULTS['DBUS']['PROPERTIES_IFACE'])
    assert reader._PROTOCOL is before and reader._diagnostics is not diagnostics
    reader.configure(device_iface='legacy.Device1', service_name='')
    assert (reader._PROTOCOL.device_iface, reader._PROTOCOL.service_name) == (
        'legacy.Device1', DEFAULTS['DBUS']['SERVICE_NAME'])


def test_bootstrap_publishes_one_validated_profile_to_the_reader():
    tree_ = ast.parse((ROOT / 'app/wiring.py').read_text())
    call_node = next(n for n in ast.walk(tree_) if isinstance(n, ast.Call)
                     and isinstance(n.func, ast.Attribute) and n.func.attr == 'configure'
                     and isinstance(n.func.value, ast.Name) and n.func.value.id == '_dbus_property_module')
    keywords = {k.arg for k in call_node.keywords}
    assert 'protocol' in keywords
    assert not keywords & {'service_name', 'device_iface', 'properties_iface', 'object_manager_iface'}
    import asha_manager.app.wiring as module
    target = Mock()
    scope = dict(vars(module), config=config({'DBUS': NAMES}), _dbus_property_module=target)
    eval(compile(ast.Expression(call_node), 'bootstrap', 'eval'), scope)
    published = target.configure.call_args.kwargs['protocol']
    assert isinstance(published, BluezProtocolSettings)
    assert (published.service_name, published.object_manager_iface) == ('test.bluez', 'test.Manager9')


# ------------------------------------------------------------------ validation
INVALID = [
    ({'DEVICE_IFACE': 'Device1'}, 'DBUS.DEVICE_IFACE must be a valid D-Bus interface name'),
    ({'GATT_SERVICE_IFACE': 'org.bluez.1Service'}, 'DBUS.GATT_SERVICE_IFACE must be a valid D-Bus interface name'),
    ({'GATT_CHAR_IFACE': 'org.bluez.Gatt-Char'}, 'DBUS.GATT_CHAR_IFACE must be a valid D-Bus interface name'),
    ({'OBJECT_MANAGER_IFACE': 'a.' + 'b' * 300}, 'DBUS.OBJECT_MANAGER_IFACE must be a valid D-Bus interface name'),
    ({'GATT_CHAR_IFACE': DEFAULTS['DBUS']['GATT_SERVICE_IFACE']},
     'DBUS.GATT_SERVICE_IFACE and DBUS.GATT_CHAR_IFACE must name different interfaces'),
    ({'DEVICE_IFACE': DEFAULTS['DBUS']['OBJECT_MANAGER_IFACE']},
     'DBUS.DEVICE_IFACE and DBUS.OBJECT_MANAGER_IFACE must name different interfaces'),
    ({'PROPERTIES_IFACE': DEFAULTS['DBUS']['ADAPTER_IFACE']},
     'DBUS.ADAPTER_IFACE and DBUS.PROPERTIES_IFACE must name different interfaces'),
    ({'UUID_BASE_FMT': '0000%s'}, "DBUS.UUID_BASE_FMT expands 'abcd' (accepted by DBUS.SHORT_UUID_PATTERN) to '0000abcd'"),
    ({'UUID_BASE_FMT': '0000%s-0000-1000-8000-00805F9B34FB'}, 'not a lowercase canonical 128-bit UUID'),
    ({'UUID_BASE_FMT': '%.0s0000abcd-0000-1000-8000-00805f9b34fb'}, "expands '1234'"),
    ({'UUID_BASE_FMT': '%s%s'}, 'expected UUID expansion format accepting one string'),
    ({'SHORT_UUID_PATTERN': '^ab$'}, "DBUS.UUID_BASE_FMT expands 'ab'"),
    ({'SHORT_UUID_PATTERN': '^[0-9a-f]{4}([0-9a-f]{4})?$'}, "expands 'abcdef12'"),
    ({'SHORT_UUID_PATTERN': '^(0x)?[0-9a-f]{4}$'}, "expands '0xabcd'"),
    ({'SHORT_UUID_PATTERN': '.'}, "expands 'a'"),
    ({'SHORT_UUID_PATTERN': '['}, 'expected valid regular expression'),
    ({'DEVICE_IFACE': 7}, 'DBUS.DEVICE_IFACE: 7 (int); expected string'),
]


@pytest.mark.parametrize('values,message', INVALID)
def test_invalid_values_are_reported_once_by_preflight(values, message):
    errors = ConfigValidator.validate(config({'DBUS': values}), CONFIG_SCHEMA)
    assert any(message in error for error in errors), errors
    assert len(errors) == 1, errors


@pytest.mark.parametrize('values,message', INVALID[::3])
def test_invalid_values_stop_bootstrap_before_any_startup_effect(tmp_path, values, message, capsys):
    code = invoke(tmp_path, {'DBUS': values, 'APP': {'PRIMARY_DEVICES': ['Aid']}})
    assert code == DEFAULTS['APP']['EXIT_CODE_CONFIG_ERROR']
    assert message in capsys.readouterr().err


def test_shared_keys_keep_their_single_advertisement_report():
    for values, key in (({'SERVICE_NAME': 'bluez'}, 'DBUS.SERVICE_NAME'),
                        ({'PROPERTIES_IFACE': 'Properties'}, 'DBUS.PROPERTIES_IFACE')):
        errors = ConfigValidator.validate(config({'DBUS': values}), CONFIG_SCHEMA)
        assert len(errors) == 1 and errors[0].startswith('Advertisement profile: ' + key), errors


def test_invalid_env_and_cli_values_are_preflight_errors():
    with patch.dict('os.environ', {'ASHA_DBUS_GATT_CHAR_IFACE': 'org.bluez.Device1'}):
        errors = ConfigValidator.validate(config(), CONFIG_SCHEMA)
    assert errors == [rewrite_message('BlueZ protocol profile: DBUS.DEVICE_IFACE and DBUS.GATT_CHAR_IFACE must name different interfaces')]
    errors = ConfigValidator.validate(config(argv=['--dbus-short-uuid-pattern=^[0-9a-f]{2}$']), CONFIG_SCHEMA)
    assert len(errors) == 1 and "expands 'ab'" in errors[0], errors


@pytest.mark.parametrize('field,bad', [
    ('service_name', 'bluez'), ('service_name', None), ('device_iface', ''), ('device_iface', None),
    ('adapter_iface', 'org..bluez'), ('gatt_service_iface', DEFAULTS['DBUS']['DEVICE_IFACE']),
    ('gatt_char_iface', 5), ('object_manager_iface', 'x'), ('properties_iface', 'org.bluez.Device1'),
    ('uuid_base_fmt', None), ('uuid_base_fmt', '%d'), ('uuid_base_fmt', '%(a)s'), ('uuid_base_fmt', 'x%sy'),
    ('short_uuid_pattern', None), ('short_uuid_pattern', '('), ('short_uuid_pattern', '^abcdef12-')])
def test_invalid_direct_values_are_rejected(field, bad):
    with pytest.raises(ValueError):
        BluezProtocolSettings(**{field: bad})


def test_accepted_edge_values_are_documented_behavior():
    disabled = BluezProtocolSettings(short_uuid_pattern='^(?!)')
    assert disabled.short_uuid_regex.match('abcd') is None
    assert BluezProtocolSettings(short_uuid_pattern='^$', uuid_base_fmt='unused %s').uuid_base_fmt == 'unused %s'
    wide = BluezProtocolSettings(short_uuid_pattern='^[0-9a-f]{8}$', uuid_base_fmt='%s-0000-1000-8000-00805f9b34fb')
    assert wide.uuid_base_fmt % 'abcd1234' == 'abcd1234-0000-1000-8000-00805f9b34fb'
    assert BluezProtocolSettings(service_name=':1.42').service_name == ':1.42'  # unique names pass the grammar


# ------------------------------------------------------------------ classification and source audit
@pytest.mark.parametrize('key', NEW_KEYS + ('DBUS.SERVICE_NAME', 'DBUS.ADAPTER_IFACE', 'DBUS.PROPERTIES_IFACE'))
def test_keys_are_session_restart_construction_contracts(key):
    bus = Mock()
    handler = ConfigChangeHandler(bus, Mock(), None)
    applier = Mock()
    handler.register_live_applier(key, applier)
    if key in NEW_KEYS:
        assert key in ConfigChangeHandler.CONSTRUCTION_KEYS
    assert handler.classify(key) == 'session_restart'
    assert handler.handle_change(key, 'old', 'new') is False
    applier.assert_not_called()
    assert not any(isinstance(c.args[0], BackendRestartRequired) for c in bus.publish.call_args_list)


def test_no_second_copies_of_the_protocol_defaults_remain_in_the_consumers():
    protocol_defaults = {DEFAULTS['DBUS'][k.split('.')[1]] for k in BluezProtocolSettings.CONFIG_KEYS.values()}
    found = []
    for rel in ('bluetooth/backend/dbus.py', 'bluetooth/dbus_property.py', 'bluetooth/controller.py',
                'app/wiring.py'):
        for node in ast.walk(ast.parse((ROOT / rel).read_text())):
            if isinstance(node, ast.Constant) and node.value in protocol_defaults:
                found.append((rel, node.value))
    # The GNOME Properties interface is CONTROLLER.GNOME_PROPERTIES_IFACE too.
    assert found == []
    source = (ROOT / 'bluetooth/backend/dbus.py').read_text()
    for key in BluezProtocolSettings.CONFIG_KEYS.values():
        assert f'"{key}"' not in source, key

