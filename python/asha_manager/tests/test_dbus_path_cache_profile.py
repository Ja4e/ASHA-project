"""D-Bus object-path caches and CLI property-reader policy.

The CLI property reader runs against fake command runners and a temporary
directory; the native backend runs as an isolated copy over the recording dbus
stub. No bus, Bluetooth, radio or real command is used.
"""
import importlib.util
import os
import sys
import threading
import time
from dataclasses import FrozenInstanceError, fields, replace
from types import SimpleNamespace as NS
from unittest.mock import Mock, patch

import pytest

from asha_manager.bluetooth import dbus_property
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import DBusDiagnosticSettings, DBusPathCacheSettings
from asha_manager.core.events import BackendRestartRequired
from test_configuration_rewiring import ROOT, config
from test_no_device_startup import invoke
from _bluez_stub import _install_dbus_stub

PATH_KEYS = ('PATH_MISS_LOG_INTERVAL', 'CACHE_MAX_SIZE', 'PATH_NEG_TTL', 'PROP_SWEEP_RETRY_SECS',
             'PROP_READ_TIMEOUT', 'PROP_SNIPPET_CHARS', 'SYSFS_ADAPTER_DIR', 'DEFAULT_ADAPTER')
KEYS = PATH_KEYS + ('ADDRESS_PARSE_WINDOW', 'PATH_LOG_DEVICE_LIMIT')
MAC = 'AA:BB:CC:DD:EE:FF'
DEFAULT = DBusPathCacheSettings()


@pytest.fixture(autouse=True)
def environment():
    clean = {k: v for k, v in os.environ.items() if not k.startswith('ASHA_')}
    with patch.dict('os.environ', clean, clear=True):
        yield


@pytest.fixture
def reader():
    saved = (dbus_property._PATHS, dbus_property._PROTOCOL, dbus_property._diagnostics, dbus_property._RE_MAC)
    dbus_property.reset_cli_cache()
    try:
        with patch.object(dbus_property.shutil, 'which', side_effect=lambda tool: tool == 'busctl'):
            yield dbus_property
    finally:
        (dbus_property._PATHS, dbus_property._PROTOCOL, dbus_property._diagnostics,
         dbus_property._RE_MAC) = saved
        dbus_property.reset_cli_cache()


@pytest.fixture
def native():
    with patch.dict(sys.modules):
        _install_dbus_stub()
        spec = importlib.util.spec_from_file_location(
            'asha_manager.bluetooth.backend._path_cache_test', ROOT / 'bluetooth/backend/dbus.py')
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        yield module


def failing(calls=None):
    def run(cmd, timeout):
        if calls is not None:
            calls.append((cmd, timeout))
        return NS(stdout='', stderr='x' * 100, returncode=1)
    return run


class Recorder:
    def __init__(self):
        self.lines = []

    def debug(self, message, *args):
        self.lines.append(message % args)


# ------------------------------------------------------------------ profile
def test_defaults_come_from_the_registry_and_the_profiles_are_frozen():
    profile = DBusPathCacheSettings.from_config(config())
    for field in fields(DBusPathCacheSettings):
        if not field.init:
            continue  # derived device/adapter regexes
        expected = DEFAULTS['DBUS'][field.name.upper()]
        # List keys are held as immutable tuples, like CONTROLLER.GDBUS_COMMAND.
        assert getattr(profile, field.name) == (tuple(expected) if isinstance(expected, list) else expected)
    assert profile == DEFAULT and DBusDiagnosticSettings.from_config(config()) == DBusDiagnosticSettings()
    with pytest.raises(FrozenInstanceError):
        profile.cache_max_size = 1
    assert DBusPathCacheSettings.capture(profile) is profile
    assert DBusPathCacheSettings.capture(NS(cache_max_size=9)).cache_max_size == 9


PRECEDENCE = [
    ('PATH_MISS_LOG_INTERVAL', (10.0, 20.0, 30.5)), ('CACHE_MAX_SIZE', (10, 20, 30)),
    ('PATH_NEG_TTL', (1.0, 2.0, 3.0)), ('PROP_SWEEP_RETRY_SECS', (1.5, 2.5, 3.5)),
    ('PROP_READ_TIMEOUT', (0.5, 0.75, 1.25)), ('PROP_SNIPPET_CHARS', (30, 40, 50)),
    ('SYSFS_ADAPTER_DIR', ('/j', '/c', '/e')), ('DEFAULT_ADAPTER', ('hci1', 'hci2', 'hci3')),
    ('ADDRESS_PARSE_WINDOW', (20, 30, 40)), ('PATH_LOG_DEVICE_LIMIT', (1, 2, 3)),
]


@pytest.mark.parametrize('key,values', PRECEDENCE, ids=[row[0] for row in PRECEDENCE])
def test_env_cli_json_precedence_reaches_the_captured_profile(key, values):
    profile = DBusDiagnosticSettings if key in ('ADDRESS_PARSE_WINDOW', 'PATH_LOG_DEVICE_LIMIT') else DBusPathCacheSettings
    json_value, cli_value, env_value = values
    data, argv = {'DBUS': {key: json_value}}, ['--dbus-' + key.lower().replace('_', '-') + '=' + str(cli_value)]
    field = key.lower()
    assert getattr(profile.from_config(config(data)), field) == json_value
    assert getattr(profile.from_config(config(data, argv)), field) == cli_value
    with patch.dict('os.environ', {'ASHA_DBUS_' + key: str(env_value)}):
        assert getattr(profile.from_config(config(data, argv)), field) == env_value


# ------------------------------------------------------------------ CLI property reader
def test_read_timeout_reaches_every_reader_command(reader):
    reader.configure(paths=replace(DEFAULT, prop_read_timeout=2.5))
    calls = []
    assert reader.read_device_property_bool(MAC, 'Connected', runner=failing(calls), adapters=['hci0']) is None
    assert calls and {timeout for _cmd, timeout in calls} == {2.5}


def test_negative_path_ttl_and_cache_bound_reach_path_resolution(reader):
    reader.configure(paths=replace(DEFAULT, path_neg_ttl=4.25, cache_max_size=2))
    for key in ('m1', 'm2', 'm3'):
        reader._path_cache[key] = ('/x', None)
    run = lambda cmd, timeout: NS(stdout='"/org/bluez/hci0/dev_X" 1 "org.bluez.Device1"', stderr='', returncode=0)
    before = time.monotonic()
    assert reader._resolve_device_path_macinput(MAC, 'Connected', 1.0, None, run) is None
    path, expiry = reader._path_cache[MAC.lower()]
    assert path is None and 4.25 <= expiry - before < 5.25
    assert list(reader._path_cache) == [MAC.lower()]  # 3 > 2 entries: cleared before storing


def test_snippet_limit_truncates_reader_log_excerpts(reader):
    reader.configure(paths=replace(DEFAULT, prop_snippet_chars=25))
    logger = Recorder()
    reader._resolve_device_path_macinput(MAC, 'Connected', 1.0, logger, failing())
    reasons = [line for line in logger.lines if 'ObjectManager' in line]
    assert reasons and "reason='" + 'x' * 25 + "'" in reasons[0]


def test_sweep_backoff_follows_a_failed_read(reader):
    reader.configure(paths=replace(DEFAULT, prop_sweep_retry_secs=7.5))
    before = time.monotonic()
    assert reader.read_device_property_bool(MAC, 'Connected', runner=failing(), adapters=['hci0']) is None
    assert 7.5 <= reader._sweep_skip_until[MAC.lower()] - before < 8.5


def test_sysfs_directory_and_default_adapter_decide_the_guessed_adapters(reader, tmp_path):
    for name in ('hci3', 'hci1', 'hci0:2048', 'other'):
        (tmp_path / name).mkdir()
    listed = replace(DEFAULT, sysfs_adapter_dir=str(tmp_path), default_adapter='hci7')
    assert reader._known_adapters(listed) == ['hci7', 'hci1', 'hci3']
    assert reader._known_adapters(replace(listed, default_adapter='hci3')) == ['hci1', 'hci3']
    reader.configure(paths=listed)
    assert reader._known_adapters() == ['hci7', 'hci1', 'hci3']
    assert reader.mac_to_object_path(MAC) == '/org/bluez/hci7/dev_AA_BB_CC_DD_EE_FF'


def test_diagnostic_window_and_preview_limit(reader):
    segment = '"Address" s ' + ' ' * 30 + '"AA:BB:CC:DD:EE:FF"'
    reader.configure(diagnostics=DBusDiagnosticSettings(address_parse_window=17, path_log_device_limit=1))
    assert reader._address_from_segment(segment) is None
    logger = Recorder()
    reader._log_path_resolution(logger, MAC, None, {'/a': '1', '/b': '2', '/c': '3'})
    assert '/a=1' in logger.lines[0] and '/b=2' not in logger.lines[0]
    reader.configure(diagnostics=DBusDiagnosticSettings(address_parse_window=60, path_log_device_limit=0))
    assert reader._address_from_segment(segment) == MAC
    logger = Recorder()
    reader._log_path_resolution(logger, MAC, None, {'/a': '1'})
    assert 'device(s) seen: none' in logger.lines[0]


def test_one_read_keeps_one_policy_snapshot(reader):
    reader.configure(paths=replace(DEFAULT, prop_read_timeout=2.5, prop_sweep_retry_secs=7.5,
                                   prop_snippet_chars=21))
    calls, logger = [], Recorder()

    def run(cmd, timeout):
        calls.append(timeout)
        # A publication during the read must not reach its later steps.
        reader._PATHS = replace(DEFAULT, prop_read_timeout=9.5, prop_sweep_retry_secs=99.0,
                                prop_snippet_chars=90)
        return NS(stdout='', stderr='y' * 100, returncode=1)
    before = time.monotonic()
    reader.read_device_property_bool(MAC, 'Connected', runner=run, adapters=['hci0'], logger=logger)
    assert len(calls) >= 2 and set(calls) == {2.5}
    assert 7.5 <= reader._sweep_skip_until[MAC.lower()] - before < 8.5
    errors = [line for line in logger.lines if "err='" in line]
    assert errors and all("err='" + 'y' * 21 + "'" in line for line in errors)


def test_configure_validates_everything_before_changing_state(reader):
    before = (reader._PATHS, reader._PROTOCOL, reader._diagnostics, reader._RE_MAC)
    for kwargs in ({'paths': DEFAULT, 'cache_max_size': 0}, {'mac_pattern': '('},
                   {'default_adapter': 'hci-0'}, {'snippet_chars': '30'},
                   {'diagnostics': NS(address_parse_window=5, path_log_device_limit=1)},
                   {'device_iface': 'bad', 'path_neg_ttl': 1.0}):
        with pytest.raises(ValueError):
            reader.configure(**kwargs)
        assert (reader._PATHS, reader._PROTOCOL, reader._diagnostics, reader._RE_MAC) == before
    reader.configure(snippet_chars=30, sysfs_adapter_dir='', default_adapter=None)
    assert reader._PATHS == replace(DEFAULT, prop_snippet_chars=30)  # empty strings are still ignored


def test_bootstrap_publishes_one_validated_paths_profile():
    import ast
    tree = ast.parse((ROOT / 'app/wiring.py').read_text())
    call = next(n for n in ast.walk(tree) if isinstance(n, ast.Call) and isinstance(n.func, ast.Attribute)
                and n.func.attr == 'configure' and getattr(n.func.value, 'id', None) == '_dbus_property_module')
    keywords = {k.arg for k in call.keywords}
    assert {'paths', 'diagnostics', 'protocol'} <= keywords
    assert not keywords & {'path_neg_ttl', 'sweep_retry_secs', 'prop_read_timeout', 'snippet_chars',
                           'cache_max_size', 'sysfs_adapter_dir', 'default_adapter'}
    import asha_manager.app.wiring as module
    target = Mock()
    eval(compile(ast.Expression(call), 'bootstrap', 'eval'),
         dict(vars(module), config=config({'DBUS': {'PATH_NEG_TTL': 3.0}}), _dbus_property_module=target))
    assert target.configure.call_args.kwargs['paths'] == replace(DEFAULT, path_neg_ttl=3.0)


# ------------------------------------------------------------------ native backend
def test_native_cache_bound_and_miss_log_interval(native):
    iface = native.BluezDBusInterface(
        config({'DBUS': {'AGENT': True, 'CACHE_MAX_SIZE': 2, 'PATH_MISS_LOG_INTERVAL': 0.0}}), Mock())
    assert (iface._cache_max_size, iface._path_miss_log_interval) == (2, 0.0)
    devices = {f'/dev{i}': {'org.bluez.Device1': {'Address': f'AA:BB:CC:DD:EE:0{i}'}} for i in range(4)}
    iface.device_manager = Mock(GetManagedObjects=Mock(return_value=devices))
    with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late read')):
        for i in range(4):
            iface.resolve_device_path(f'AA:BB:CC:DD:EE:0{i}')
        assert len(iface._device_paths) == 1  # cleared once the bound of 2 was exceeded
        iface.logger = Mock()
        iface._log_path_miss(MAC)
        iface._log_path_miss(MAC)
    assert iface.logger.debug.call_count == 2  # interval 0: every miss is logged


def test_native_default_interval_rate_limits_misses(native):
    iface = native.BluezDBusInterface(config({'DBUS': {'AGENT': True}}), Mock())
    iface.logger = Mock()
    iface._log_path_miss(MAC)
    iface._log_path_miss(MAC)
    assert iface.logger.debug.call_count == 1 and iface._path_miss_log_interval == 30.0


def test_native_backend_rejects_an_invalid_profile_before_the_bus(native):
    from _bluez_stub import _StubSystemBus
    before = len(_StubSystemBus.sysbus_calls)
    with pytest.raises(ValueError, match='DBUS.DEFAULT_ADAPTER'):
        native.BluezDBusInterface(config({'DBUS': {'AGENT': True, 'DEFAULT_ADAPTER': 'hci/0'}}), Mock())
    assert len(_StubSystemBus.sysbus_calls) == before


# ------------------------------------------------------------------ validation
INVALID = [
    ({'DEFAULT_ADAPTER': 'hci-0'}, 'D-Bus path cache policy: DBUS.DEFAULT_ADAPTER must be a D-Bus object-path element'),
    ({'DEFAULT_ADAPTER': ''}, 'DBUS.DEFAULT_ADAPTER must be a D-Bus object-path element'),
    ({'SYSFS_ADAPTER_DIR': ''}, 'DBUS.SYSFS_ADAPTER_DIR requires a nonempty path without NUL'),
    ({'SYSFS_ADAPTER_DIR': '/sys/\u0000x'}, 'DBUS.SYSFS_ADAPTER_DIR requires a nonempty path without NUL'),
    ({'CACHE_MAX_SIZE': 0}, 'DBUS.CACHE_MAX_SIZE: 0 (int); expected >= 1'),
    ({'PATH_NEG_TTL': -1}, 'DBUS.PATH_NEG_TTL: -1 (int); expected >= 0.0'),
    ({'PROP_READ_TIMEOUT': 0}, 'DBUS.PROP_READ_TIMEOUT: 0 (int); expected >= 0.1'),
    ({'PROP_SNIPPET_CHARS': 5}, 'DBUS.PROP_SNIPPET_CHARS: 5 (int); expected >= 20'),
    ({'ADDRESS_PARSE_WINDOW': 16}, 'DBUS.ADDRESS_PARSE_WINDOW: 16 (int); expected >= 17'),
    ({'PATH_LOG_DEVICE_LIMIT': -1}, 'DBUS.PATH_LOG_DEVICE_LIMIT: -1 (int); expected >= 0'),
    ({'PATH_MISS_LOG_INTERVAL': 'nan'}, 'expected finite'),
]


@pytest.mark.parametrize('values,message', INVALID)
def test_invalid_values_are_reported_once_by_preflight(values, message):
    errors = ConfigValidator.validate(config({'DBUS': values}), CONFIG_SCHEMA)
    assert len(errors) == 1 and message in errors[0], errors


@pytest.mark.parametrize('values,message', INVALID[::3])
def test_invalid_values_stop_bootstrap_before_any_startup_effect(tmp_path, values, message, capsys):
    code = invoke(tmp_path, {'DBUS': values, 'APP': {'PRIMARY_DEVICES': ['Aid']}})
    assert code == DEFAULTS['APP']['EXIT_CODE_CONFIG_ERROR']
    assert message in capsys.readouterr().err


@pytest.mark.parametrize('field,bad', [
    ('path_miss_log_interval', -0.1), ('path_miss_log_interval', float('inf')), ('path_neg_ttl', True),
    ('prop_sweep_retry_secs', None), ('prop_read_timeout', 0), ('prop_read_timeout', 10 ** 400),
    ('prop_read_timeout', threading.TIMEOUT_MAX * 2),
    ('cache_max_size', 0), ('cache_max_size', 2.0), ('prop_snippet_chars', -1), ('prop_snippet_chars', '20'),
    ('sysfs_adapter_dir', ''), ('sysfs_adapter_dir', None), ('default_adapter', 'hci 0'),
    ('default_adapter', None)])
def test_invalid_direct_path_values_are_rejected(field, bad):
    with pytest.raises(ValueError, match=field.upper()):
        DBusPathCacheSettings(**{field: bad})


@pytest.mark.parametrize('field,bad', [('address_parse_window', 16), ('address_parse_window', 20.0),
                                       ('path_log_device_limit', -1), ('path_log_device_limit', True)])
def test_invalid_direct_diagnostic_values_are_rejected(field, bad):
    with pytest.raises(ValueError, match=field.upper()):
        DBusDiagnosticSettings(**{field: bad})


def test_accepted_edges():
    edge = DBusPathCacheSettings(path_miss_log_interval=0, path_neg_ttl=0, prop_sweep_retry_secs=0,
                                 prop_snippet_chars=0, cache_max_size=1, sysfs_adapter_dir='relative/dir',
                                 default_adapter='hci_10')
    assert (edge.cache_max_size, edge.default_adapter) == (1, 'hci_10')
    assert DBusDiagnosticSettings(address_parse_window=17, path_log_device_limit=0).address_parse_window == 17


# ------------------------------------------------------------------ classification and source audit
@pytest.mark.parametrize('key', ['DBUS.' + key for key in KEYS])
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


def test_no_piecemeal_globals_or_late_reads_remain():
    import ast
    reader_source = (ROOT / 'bluetooth/dbus_property.py').read_text()
    names = {node.id for node in ast.walk(ast.parse(reader_source)) if isinstance(node, ast.Name)}
    for name in ('_PATH_NEG_TTL', '_SWEEP_RETRY_SECS', '_PROP_READ_TIMEOUT', '_PROP_SNIPPET_CHARS',
                 '_CACHE_MAX_SIZE', '_SYSFS_ADAPTER_DIR', '_DEFAULT_ADAPTER'):
        assert name not in names, name
    assert "DEFAULTS['DBUS']" not in reader_source
    native_source = (ROOT / 'bluetooth/backend/dbus.py').read_text()
    for key in PATH_KEYS:
        assert f'"DBUS.{key}"' not in native_source, key

