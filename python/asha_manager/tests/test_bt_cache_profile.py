"""Known-device enumeration cache policy, BT_CACHE.*.

The command runs as a stand-in Python script inside tmp_path or as a mocked
cached_cmd. No Bluetooth, D-Bus, audio or radio operation runs.
"""
from asha_manager.config.keymap import rewrite_message
import ast
import os
import sys
import threading
import time
from dataclasses import FrozenInstanceError
from types import SimpleNamespace as NS
from unittest.mock import Mock, call, patch

import pytest

from asha_manager.bluetooth import cache as module
from asha_manager.bluetooth.backend.bluetoothctl import BluetoothctlBackend
from asha_manager.bluetooth.cache import BluetoothCache, DeviceEnumerationError
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import BluetoothCacheSettings, CmdSettings
from asha_manager.app import wiring as bootstrap
from asha_manager.core.events import BackendRestartRequired
from asha_manager.process import subprocess_cache
from test_configuration_rewiring import ROOT, bootstrap_settings, config
from test_no_device_startup import invoke

KEYS = ('BT_CACHE.TTL', 'BT_CACHE.NEGATIVE_TTL', 'BT_CACHE.FETCH_WAIT_TIMEOUT', 'BT_CACHE.DEVICES_COMMAND')
LEFT, RIGHT = 'AA:BB:CC:DD:EE:01', 'AA:BB:CC:DD:EE:02'
ROWS = f'Device {LEFT} Left Aid\nDevice {RIGHT} Right Aid'
PARSED = {LEFT: 'Left Aid', RIGHT: 'Right Aid'}
LATE = AssertionError('late configuration read')

FAKE_BLUETOOTHCTL = r'''
import os, sys, time
with open(os.environ['FAKE_BT_LOG'], 'a') as log:
    log.write('|'.join(sys.argv[1:]) + '\n')
mode = open(os.environ['FAKE_BT_MODE']).read().strip()
if mode == 'rows':
    print('Agent registered')
    print('Device AA:BB:CC:DD:EE:01 Left Aid')
    print('Device AA:BB:CC:DD:EE:02 Right Aid')
elif mode == 'empty':
    print('No default controller available')
elif mode == 'invalid':
    print('Invalid command in menu main: ' + sys.argv[-1])
    print('Device AA:BB:CC:DD:EE:09 Not a listing')
    sys.exit(1)
elif mode == 'hang':
    time.sleep(30)
'''


@pytest.fixture(autouse=True)
def environment():
    clean = {k: v for k, v in os.environ.items() if not k.startswith(('ASHA_', 'FAKE_BT_'))}
    with patch.dict('os.environ', clean, clear=True):
        yield


class Clock:
    """Stands in for the cache module's time; threading keeps the real clock."""

    def __init__(self, now=1000.0):
        self.now = now

    def monotonic(self):
        return self.now


def cache_for(data=None, argv=(), logger=None, **kwargs):
    """BluetoothCache built from the bootstrap's actual settings expression."""
    settings = bootstrap_settings('cache_settings', config(data, list(argv)))
    return BluetoothCache(settings, logger or Mock(), **kwargs)


@pytest.fixture
def fake(tmp_path):
    script, log, mode = tmp_path / 'bluetoothctl.py', tmp_path / 'calls.log', tmp_path / 'mode'
    script.write_text(FAKE_BLUETOOTHCTL)
    log.write_text('')
    os.environ.update(FAKE_BT_LOG=str(log), FAKE_BT_MODE=str(mode))

    def run(set_mode=None):
        if set_mode is not None:
            mode.write_text(set_mode)
        return log.read_text().splitlines()
    run.argv = [sys.executable, str(script)]
    return run


def cmd_settings(timeout=5.0):
    return CmdSettings(default_timeout=timeout)


def create_slice(first, count):
    tree = ast.parse((ROOT / 'app/wiring.py').read_text())
    # The Bootstrap stage method whose own statements assign `first`.
    stage = next(n for n in ast.walk(tree) if isinstance(n, ast.FunctionDef) and any(
        isinstance(s, ast.Assign) and any(isinstance(t, ast.Name) and t.id == first for t in s.targets)
        for s in n.body))
    names = [next((t.id for t in s.targets if isinstance(t, ast.Name)), None)
             if isinstance(s, ast.Assign) else None for s in stage.body]
    start = names.index(first)
    body = stage.body[start:start + count]
    return compile(ast.Module(body=body, type_ignores=[]), str(ROOT / 'app/wiring.py'), 'exec'), body


# ------------------------------------------------------------------ profile and wiring
def test_defaults_come_from_the_registry_and_are_captured_frozen():
    settings = bootstrap_settings('cache_settings', config())
    assert (settings.ttl, settings.negative_ttl, settings.fetch_wait_timeout, settings.devices_command) == (
        DEFAULTS['BT_CACHE']['TTL'], DEFAULTS['BT_CACHE']['NEGATIVE_TTL'],
        DEFAULTS['BT_CACHE']['FETCH_WAIT_TIMEOUT'], DEFAULTS['BT_CACHE']['DEVICES_COMMAND']) == (
        5.0, 2.0, 10.0, 'devices')
    assert settings.bluetoothctl_cmd == ('bluetoothctl',)
    assert settings.device_pattern == DEFAULTS['REGEX']['DEVICE_PATTERN']
    with pytest.raises(FrozenInstanceError):
        settings.ttl = 1.0
    cache = BluetoothCache(settings, Mock())
    assert cache.settings is settings
    assert (cache.ttl, cache.negative_ttl) == (5.0, 2.0)
    for name in ('ttl', 'negative_ttl', 'settings'):
        with pytest.raises(AttributeError):
            setattr(cache, name, 1.0)


def test_bootstrap_builds_one_snapshot_and_hands_that_cache_to_the_bluetoothctl_backend():
    code, body = create_slice('cache_settings', 3)
    assert isinstance(body[2], ast.If)
    cfg = config({'BT_CACHE': {'TTL': 7.5, 'NEGATIVE_TTL': 0.75, 'FETCH_WAIT_TIMEOUT': 0.4,
                               'DEVICES_COMMAND': 'paired-devices'}})
    commands = cmd_settings(3.0)
    scope = dict(vars(bootstrap), config=cfg, logger=Mock(), use_dbus=False, gtk_enabled=False,
                 bluetooth_pool=Mock(), cmd_settings=commands,
                 thread_settings=bootstrap.ThreadSettings.from_config(cfg))
    exec(code, scope)
    settings, cache, backend = scope['cache_settings'], scope['bluetooth_cache'], scope['backend']
    assert isinstance(backend, BluetoothctlBackend) and backend.cache is cache
    assert cache.settings is settings and cache._cmd_settings is commands
    assert (settings.ttl, settings.negative_ttl, settings.fetch_wait_timeout, settings.devices_command) == (
        7.5, 0.75, 0.4, 'paired-devices')
    with patch.object(module, 'cached_cmd', return_value=ROWS) as run:
        assert backend.scan_devices() == PARSED
    run.assert_called_once_with(['bluetoothctl', 'paired-devices'], ttl=0, cmd_settings=commands,
                                require_success=True)


def test_dbus_backend_never_receives_or_queries_the_cache():
    code, _ = create_slice('cache_settings', 3)
    dbus_backend = Mock(name='DBusBackend')
    scope = dict(vars(bootstrap), config=config({'BT_CACHE': {'DEVICES_COMMAND': 'paired-devices'}}),
                 logger=Mock(), use_dbus=True, gtk_enabled=False, bluetooth_pool=Mock(), cmd_settings=None,
                 thread_settings=Mock(), DBusBackend=dbus_backend, BluetoothctlBackend=Mock(side_effect=LATE))
    with patch.object(module, 'cached_cmd', side_effect=LATE):
        exec(code, scope)
    cache = scope['bluetooth_cache']
    assert cache.settings.devices_command == 'paired-devices'  # constructed and validated in both modes
    assert cache not in dbus_backend.call_args.args and cache not in dbus_backend.call_args.kwargs.values()


PRECEDENCE = [
    ('BT_CACHE.TTL', 'ASHA_BT_CACHE_TTL', '--bt-cache-ttl', (7.5, 8.5, 9.5), 'ttl', float),
    ('BT_CACHE.NEGATIVE_TTL', 'ASHA_BT_CACHE_NEGATIVE_TTL', '--bt-cache-negative-ttl', (0.5, 0.25, 0),
     'negative_ttl', float),
    ('BT_CACHE.FETCH_WAIT_TIMEOUT', 'ASHA_BT_CACHE_FETCH_WAIT_TIMEOUT', '--bt-cache-fetch-wait-timeout',
     (1.5, 2.5, 0.125), 'fetch_wait_timeout', float),
    ('BT_CACHE.DEVICES_COMMAND', 'ASHA_BT_CACHE_DEVICES_COMMAND', '--bt-cache-devices-command',
     ('paired-devices', 'cli-devices', 'env-devices'), 'devices_command', str),
]


@pytest.mark.parametrize('key,env,flag,values,field,expect', PRECEDENCE, ids=[row[0] for row in PRECEDENCE])
def test_env_cli_json_precedence_reaches_the_captured_cache_policy(key, env, flag, values, field, expect):
    section, name = key.split('.')
    json_value, cli_value, env_value = values
    data, argv = {section: {name: json_value}}, [f'{flag}={cli_value}']

    def read(argv=()):
        return getattr(cache_for(data, argv).settings, field)
    assert read() == expect(json_value)
    assert read(argv) == expect(cli_value)
    with patch.dict('os.environ', {env: str(env_value)}):
        assert read(argv) == expect(env_value)


# ------------------------------------------------------------------ TTL / NEGATIVE_TTL consumers
def test_configured_ttl_reuses_a_success_until_it_expires():
    clock = Clock()
    cache = cache_for({'BT_CACHE': {'TTL': 7.5}})
    with patch.object(module, 'time', clock), patch.object(module, 'cached_cmd', return_value=ROWS) as run:
        assert cache.get_devices() == PARSED
        clock.now += 7.49
        assert cache.get_devices() == PARSED
        assert run.call_count == 1
        clock.now += 0.01
        assert cache.get_devices() == PARSED
        assert run.call_count == 2
        cache.get_devices(force_refresh=True)
        assert run.call_count == 3


def test_a_successful_empty_listing_is_cached_as_success():
    clock = Clock()
    cache = cache_for({'BT_CACHE': {'TTL': 3.0, 'NEGATIVE_TTL': 0.5}})
    with patch.object(module, 'time', clock), \
         patch.object(module, 'cached_cmd', return_value='No default controller available') as run:
        assert cache.get_devices() == {}
        clock.now += 2.9  # beyond NEGATIVE_TTL, inside TTL
        assert cache.get_devices() == {}
    assert run.call_count == 1


def test_zero_ttl_disables_reuse():
    cache = cache_for({'BT_CACHE': {'TTL': 0}})
    with patch.object(module, 'time', Clock()), patch.object(module, 'cached_cmd', return_value=ROWS) as run:
        for _ in range(3):
            assert cache.get_devices() == PARSED
    assert run.call_count == 3


def test_configured_negative_ttl_suppresses_only_after_a_failed_fetch():
    clock, logger = Clock(), Mock()
    cache = cache_for({'BT_CACHE': {'TTL': 30.0, 'NEGATIVE_TTL': 0.75}}, logger=logger)
    with patch.object(module, 'time', clock), patch.object(module, 'cached_cmd', return_value=None) as run:
        assert cache.get_devices() == {}
        assert cache.cache['devices'][1] is BluetoothCache._FETCH_FAILED
        clock.now += 0.74
        assert cache.get_devices() == {}
        assert run.call_count == 1
        clock.now += 0.01  # a failure is never reused for the 30 s success TTL
        assert cache.get_devices() == {}
        assert run.call_count == 2
        run.return_value = ROWS
        clock.now += 0.75
        assert cache.get_devices() == PARSED
        clock.now += 29.0
        assert cache.get_devices() == PARSED
        assert run.call_count == 3
    message, error = logger.warning.call_args_list[0].args
    assert message == 'BluetoothCache fetch failed: %s' and isinstance(error, DeviceEnumerationError)
    assert "'bluetoothctl devices' did not complete successfully" in str(error)


def test_zero_negative_ttl_allows_an_immediate_retry():
    cache = cache_for({'BT_CACHE': {'NEGATIVE_TTL': 0}})
    with patch.object(module, 'time', Clock()), patch.object(module, 'cached_cmd', side_effect=[None, ROWS]) as run:
        assert cache.get_devices() == {}
        assert cache.get_devices() == PARSED
    assert run.call_count == 2


def test_default_policy_retries_a_failure_after_two_seconds_not_the_five_second_ttl():
    """Baseline change: failures used to be cached as an empty success for TTL."""
    clock = Clock()
    cache = cache_for()
    with patch.object(module, 'time', clock), patch.object(module, 'cached_cmd', side_effect=[None, ROWS]) as run:
        assert cache.get_devices() == {}
        clock.now += 1.99
        assert cache.get_devices() == {}
        clock.now += 0.01
        assert cache.get_devices() == PARSED
    assert run.call_count == 2


def test_dbus_supplied_fetch_failures_keep_the_negative_ttl_path():
    clock = Clock()
    source = Mock()
    source.scan_devices.side_effect = [RuntimeError('proxy unavailable'), {LEFT: 'Left Aid'}]
    cache = cache_for({'BT_CACHE': {'NEGATIVE_TTL': 1.5}}, dbus_backend=source)
    with patch.object(module, 'time', clock), patch.object(module, 'cached_cmd', side_effect=LATE):
        assert cache.get_devices() == {}
        clock.now += 1.4
        assert cache.get_devices() == {}
        clock.now += 0.1
        assert cache.get_devices() == {LEFT: 'Left Aid'}
    assert source.scan_devices.call_count == 2


# ------------------------------------------------------------------ real command path
def test_real_command_receives_the_configured_devices_command(fake):
    fake('rows')
    cache = cache_for({'BTP': {'BLUETOOTHCTL_CMD': fake.argv}, 'BT_CACHE': {'DEVICES_COMMAND': 'paired-devices'}},
                      cmd_settings=cmd_settings())
    assert cache.get_devices() == PARSED
    assert fake() == ['paired-devices']


@pytest.mark.parametrize('mode,timeout', [('invalid', 5.0), ('hang', 0.3)])
def test_real_nonzero_exit_or_timeout_is_a_failed_fetch_under_negative_ttl(fake, mode, timeout):
    clock, logger = Clock(), Mock()
    fake(mode)
    cache = cache_for({'BTP': {'BLUETOOTHCTL_CMD': fake.argv}, 'BT_CACHE': {'NEGATIVE_TTL': 0.5, 'TTL': 60}},
                      logger=logger, cmd_settings=cmd_settings(timeout))
    with patch.object(module, 'time', clock):
        assert cache.get_devices() == {}  # rows printed before a nonzero exit are not a listing
        assert cache.cache['devices'][1] is BluetoothCache._FETCH_FAILED
        clock.now += 0.49
        assert cache.get_devices() == {}
        assert fake() == ['devices']
        fake('rows')
        clock.now += 0.01
        assert cache.get_devices() == PARSED
        assert fake() == ['devices', 'devices']
    assert logger.warning.call_args_list[0].args[0] == 'BluetoothCache fetch failed: %s'


def test_real_launch_failure_is_a_failed_fetch(tmp_path):
    cache = cache_for({'BTP': {'BLUETOOTHCTL_CMD': [str(tmp_path / 'missing-bluetoothctl')]}},
                      cmd_settings=cmd_settings())
    with patch.object(module, 'time', Clock()):
        assert cache.get_devices() == {}
    assert cache.cache['devices'][1] is BluetoothCache._FETCH_FAILED


def test_real_empty_listing_is_cached_as_success(fake):
    clock = Clock()
    fake('empty')
    cache = cache_for({'BTP': {'BLUETOOTHCTL_CMD': fake.argv}, 'BT_CACHE': {'TTL': 4.0, 'NEGATIVE_TTL': 0.1}},
                      cmd_settings=cmd_settings())
    with patch.object(module, 'time', clock):
        assert cache.get_devices() == {}
        clock.now += 3.9
        assert cache.get_devices() == {}
    assert cache.cache['devices'][1] == {}
    assert fake() == ['devices']


def test_whitespace_in_the_command_stays_one_argument_and_fails_like_bluetoothctl(fake):
    fake('invalid')
    cache = cache_for({'BTP': {'BLUETOOTHCTL_CMD': fake.argv}, 'BT_CACHE': {'DEVICES_COMMAND': 'devices Paired'}},
                      cmd_settings=cmd_settings())
    with patch.object(module, 'time', Clock()):
        assert cache.get_devices() == {}
    assert cache.cache['devices'][1] is BluetoothCache._FETCH_FAILED
    assert fake() == ['devices Paired']


# ------------------------------------------------------------------ FETCH_WAIT_TIMEOUT consumer
@pytest.mark.parametrize('previous,expected', [({RIGHT: 'Old'}, {RIGHT: 'Old'}), (None, {})])
def test_configured_wait_bounds_a_caller_behind_an_in_progress_fetch(previous, expected):
    logger = Mock()
    cache = cache_for({'BT_CACHE': {'FETCH_WAIT_TIMEOUT': 0.2, 'TTL': 0}}, logger=logger)
    if previous is not None:
        cache.cache['devices'] = (0.0, previous)  # expired success
    spy = Mock(wraps=cache._fetch_cond)
    cache._fetch_cond = spy
    started, release = threading.Event(), threading.Event()

    def slow(argv, **kwargs):
        started.set()
        release.wait(10)
        return ROWS
    with patch.object(module, 'cached_cmd', side_effect=slow) as run:
        first = threading.Thread(target=cache.get_devices, daemon=True)
        first.start()
        try:
            assert started.wait(5)
            begin = time.monotonic()
            assert cache.get_devices() == expected
            waited = time.monotonic() - begin
            assert first.is_alive()  # returned while the other fetch was still running
        finally:
            release.set()
            first.join(5)
    assert spy.wait.call_args_list[0] == call(timeout=0.2)
    assert 0.1 <= waited < 5.0
    assert run.call_count == 1
    assert call('BluetoothCache fetch timed out; returning stale cache') in logger.warning.call_args_list


def test_waiter_reuses_the_fresh_result_when_the_fetch_finishes_in_time():
    cache = cache_for({'BT_CACHE': {'FETCH_WAIT_TIMEOUT': 5.0}})
    started, release = threading.Event(), threading.Event()
    results = []

    def slow(argv, **kwargs):
        started.set()
        release.wait(10)
        return ROWS
    with patch.object(module, 'cached_cmd', side_effect=slow) as run:
        first = threading.Thread(target=lambda: results.append(cache.get_devices()), daemon=True)
        first.start()
        assert started.wait(5)
        timer = threading.Timer(0.1, release.set)
        timer.start()
        results.append(cache.get_devices())
        first.join(5)
        timer.join(5)
    assert results == [PARSED, PARSED] and run.call_count == 1


# ------------------------------------------------------------------ cached_cmd opt-in
def test_require_success_turns_only_a_nonzero_exit_into_none(fake):
    commands = cmd_settings()
    fake('invalid')
    with patch.object(subprocess_cache, 'logger') as logger:
        assert subprocess_cache.cached_cmd(fake.argv + ['x'], ttl=0, cmd_settings=commands,
                                           require_success=True) is None
        # Existing callers keep the diagnostic output of a failed command.
        assert 'Invalid command in menu main: x' in subprocess_cache.cached_cmd(
            fake.argv + ['x'], ttl=0, cmd_settings=commands)
    assert logger.warning.call_count == 2
    fake('empty')
    assert subprocess_cache.cached_cmd(fake.argv + ['devices'], ttl=0, cmd_settings=commands,
                                       require_success=True) == 'No default controller available'


@pytest.mark.parametrize('flag', [1, 'yes', None])
def test_require_success_must_be_boolean_before_any_command(flag):
    with patch.object(subprocess_cache.subprocess, 'run') as run:
        with pytest.raises(TypeError):
            subprocess_cache.cached_cmd(['true'], ttl=0, require_success=flag)
    run.assert_not_called()


def test_only_the_device_enumeration_requires_success():
    users = []
    for path in sorted(ROOT.rglob('*.py')):
        if 'tests' in path.relative_to(ROOT).parts:
            continue
        for node in ast.walk(ast.parse(path.read_text())):
            if isinstance(node, ast.Call) and any(k.arg == 'require_success' for k in node.keywords):
                users.append((path.relative_to(ROOT).as_posix(),
                              next(k.value.value for k in node.keywords if k.arg == 'require_success')))
    assert users == [('bluetooth/cache.py', True)]


# ------------------------------------------------------------------ validation
INVALID = [
    ({'BT_CACHE': {'TTL': -0.5}}, 'BT_CACHE.TTL: -0.5 (float); expected >= 0.0'),
    ({'BT_CACHE': {'TTL': 'inf'}}, "BT_CACHE.TTL: 'inf' (str); expected finite"),
    ({'BT_CACHE': {'TTL': 'random:1,5'}}, 'random:/static: syntax is not supported'),
    ({'BT_CACHE': {'TTL': 'soon'}}, 'coercion failed'),
    ({'BT_CACHE': {'NEGATIVE_TTL': -1}}, 'BT_CACHE.NEGATIVE_TTL: -1 (int); expected >= 0.0'),
    ({'BT_CACHE': {'NEGATIVE_TTL': 'nan'}}, "BT_CACHE.NEGATIVE_TTL: 'nan' (str); expected finite"),
    ({'BT_CACHE': {'FETCH_WAIT_TIMEOUT': 0}}, 'BT_CACHE.FETCH_WAIT_TIMEOUT: 0 (int); expected >= 0.001'),
    ({'BT_CACHE': {'FETCH_WAIT_TIMEOUT': threading.TIMEOUT_MAX * 2}},
     f'expected <= {threading.TIMEOUT_MAX}'),
    ({'BT_CACHE': {'DEVICES_COMMAND': ''}}, 'BT_CACHE.DEVICES_COMMAND requires a nonblank command without NUL'),
    ({'BT_CACHE': {'DEVICES_COMMAND': ' \t'}}, 'BT_CACHE.DEVICES_COMMAND requires a nonblank command'),
    ({'BT_CACHE': {'DEVICES_COMMAND': 'dev\u0000ices'}}, 'requires a nonblank command without NUL'),
    ({'BT_CACHE': {'DEVICES_COMMAND': ['devices']}}, "BT_CACHE.DEVICES_COMMAND: ['devices'] (list); expected string"),
]


@pytest.mark.parametrize('data,message', INVALID)
def test_invalid_values_are_reported_once_by_preflight(data, message):
    (section, values), = data.items()
    key = f'{section}.{next(iter(values))}'
    errors = ConfigValidator.validate(config(data), CONFIG_SCHEMA)
    assert any(message in error for error in errors), errors
    assert sum(key in error for error in errors) == 1, errors


@pytest.mark.parametrize('data,message', INVALID[::2])
def test_invalid_values_stop_bootstrap_before_any_cache_or_startup_effect(tmp_path, data, message, capsys):
    with patch.object(bootstrap, 'BluetoothCache') as cache:
        code = invoke(tmp_path, dict(data, APP={'PRIMARY_DEVICES': ['Aid']}))
    assert code == DEFAULTS['APP']['EXIT_CODE_CONFIG_ERROR']
    assert message in capsys.readouterr().err
    cache.assert_not_called()


def test_invalid_env_and_cli_values_are_preflight_errors():
    with patch.dict('os.environ', {'ASHA_BT_CACHE_DEVICES_COMMAND': '\udc80'}):
        errors = ConfigValidator.validate(config(), CONFIG_SCHEMA)
    assert errors == [rewrite_message("Known-device cache policy: BT_CACHE.DEVICES_COMMAND requires UTF-8 text, not '\\udc80'")]
    errors = ConfigValidator.validate(config(argv=['--bt-cache-negative-ttl=-2']), CONFIG_SCHEMA)
    assert len(errors) == 1 and errors[0].startswith("BT_CACHE.NEGATIVE_TTL: '-2' (str); expected >= 0.0"), errors


def test_argv_and_grammar_errors_stay_with_their_own_policies():
    for data, key in (({'BTP': {'BLUETOOTHCTL_CMD': []}}, 'BTP.BLUETOOTHCTL_CMD'),
                      ({'REGEX': {'DEVICE_PATTERN': '['}}, 'REGEX.DEVICE_PATTERN')):
        errors = ConfigValidator.validate(config(data), CONFIG_SCHEMA)
        assert errors and any(key in e for e in errors)
        assert not any(e.startswith('Known-device cache policy') for e in errors), errors


GOOD = dict(ttl=5.0, negative_ttl=2.0, bluetoothctl_cmd=['bluetoothctl'])
FIELD_KEYS = {'ttl': 'BT_CACHE.TTL', 'negative_ttl': 'BT_CACHE.NEGATIVE_TTL',
              'fetch_wait_timeout': 'BT_CACHE.FETCH_WAIT_TIMEOUT', 'devices_command': 'BT_CACHE.DEVICES_COMMAND',
              'bluetoothctl_cmd': 'BTP.BLUETOOTHCTL_CMD', 'device_pattern': 'REGEX.DEVICE_PATTERN'}


@pytest.mark.parametrize('field,bad', [
    ('ttl', -1), ('ttl', float('nan')), ('ttl', float('inf')), ('ttl', True), ('ttl', None), ('ttl', '5'),
    ('ttl', 10 ** 400), ('negative_ttl', -0.001), ('negative_ttl', None), ('negative_ttl', False),
    ('fetch_wait_timeout', 0), ('fetch_wait_timeout', -1.0), ('fetch_wait_timeout', threading.TIMEOUT_MAX * 2),
    ('fetch_wait_timeout', float('nan')), ('fetch_wait_timeout', True), ('fetch_wait_timeout', None),
    ('devices_command', ''), ('devices_command', '   '), ('devices_command', 'a\0b'), ('devices_command', None),
    ('devices_command', 5), ('devices_command', '\udc80'),
    ('bluetoothctl_cmd', []), ('bluetoothctl_cmd', ['']), ('bluetoothctl_cmd', ['bt', None]),
    ('bluetoothctl_cmd', 'bluetoothctl'), ('bluetoothctl_cmd', ['bt\0']), ('device_pattern', None)])
def test_invalid_direct_values_are_rejected_before_cache_resources(field, bad):
    with pytest.raises(ValueError) as rejected:
        BluetoothCacheSettings(**dict(GOOD, **{field: bad}))
    assert str(rejected.value).startswith(FIELD_KEYS[field] + ' requires')
    carrier = NS(**dict(GOOD, **{field: bad}))
    with patch.object(module.threading, 'Lock') as lock:
        with pytest.raises(ValueError):
            BluetoothCache(carrier, Mock())
    lock.assert_not_called()


def test_accepted_edge_values_are_documented_behavior():
    edge = BluetoothCacheSettings(0, 0, ('bt',), fetch_wait_timeout=threading.TIMEOUT_MAX,
                                  devices_command='devices Paired')
    assert (edge.ttl, edge.negative_ttl, edge.fetch_wait_timeout) == (0, 0, threading.TIMEOUT_MAX)
    assert edge.devices_command == 'devices Paired'  # one argument; bluetoothctl rejects it at run time
    assert BluetoothCacheSettings(3, 1, ['bt'], 0.0005).fetch_wait_timeout == 0.0005  # schema min is 0.001
    captured = BluetoothCacheSettings.capture(NS(ttl=1, negative_ttl=2, bluetoothctl_cmd=['bt'],
                                                 devices_command='paired-devices'))
    assert (captured.devices_command, captured.fetch_wait_timeout) == ('paired-devices', 10.0)
    assert BluetoothCacheSettings.capture(captured) is captured


def test_bootstrap_rejects_failed_conversions_instead_of_substituting_defaults():
    cfg = config()
    original = cfg.get

    def get(key, hint=None, fallback=None, **kwargs):
        if key == 'BT_CACHE.NEGATIVE_TTL':
            return fallback
        return original(key, hint, fallback, **kwargs)
    with patch.object(type(cfg), 'get', side_effect=get):  # slotted resolver: patch the class
        with pytest.raises(ValueError, match='BT_CACHE.NEGATIVE_TTL requires finite nonnegative seconds'):
            bootstrap_settings('cache_settings', cfg)


# ------------------------------------------------------------------ snapshot isolation and refresh
def test_no_late_configuration_default_or_environment_reads_after_construction():
    clock = Clock()
    cfg = config({'BT_CACHE': {'TTL': 6.0, 'NEGATIVE_TTL': 0.5, 'DEVICES_COMMAND': 'paired-devices'}})
    cache = BluetoothCache(bootstrap_settings('cache_settings', cfg), Mock())
    with patch.object(type(cfg), 'get', side_effect=LATE), patch.object(type(cfg), 'get_raw', side_effect=LATE), \
         patch.dict(DEFAULTS['BT_CACHE'], {'TTL': 0.0, 'NEGATIVE_TTL': 99.0, 'DEVICES_COMMAND': 'late'}), \
         patch.dict('os.environ', {'ASHA_BT_CACHE_TTL': '0', 'ASHA_BT_CACHE_DEVICES_COMMAND': 'late'}), \
         patch.object(module, 'time', clock), patch.object(module, 'cached_cmd', side_effect=[None, ROWS]) as run:
        assert cache.get_devices() == {}
        clock.now += 0.5
        assert cache.get_devices() == PARSED
        clock.now += 5.9
        assert cache.get_devices() == PARSED
    assert [c.args[0] for c in run.call_args_list] == [['bluetoothctl', 'paired-devices']] * 2


def test_one_operation_uses_one_policy_snapshot():
    source = (ROOT / 'bluetooth/cache.py').read_text()
    tree = ast.parse(source)
    query = next(n for n in ast.walk(tree) if isinstance(n, ast.FunctionDef) and n.name == '_cached_query')
    reads = {n.attr for n in ast.walk(query) if isinstance(n, ast.Attribute)
             and isinstance(n.value, ast.Name) and n.value.id == 'self'}
    assert '_settings' in reads
    assert not reads & {'ttl', 'negative_ttl', '_fetch_wait_timeout', 'settings'}


@pytest.mark.parametrize('key', KEYS)
def test_keys_are_session_restart_construction_contracts(key):
    bus = Mock()
    handler = ConfigChangeHandler(bus, Mock(), None)
    applier = Mock()
    handler.register_live_applier(key, applier)
    assert any(key.startswith(prefix) for prefix in ConfigChangeHandler.CONSTRUCTION_PREFIXES)
    assert handler.classify(key) == 'session_restart'
    assert handler.handle_change(key, 'old', 'new') is False
    applier.assert_not_called()
    assert not any(isinstance(c.args[0], BackendRestartRequired) for c in bus.publish.call_args_list)


def test_no_duplicate_defaults_or_fallback_reads_remain_in_the_owners():
    source = (ROOT / 'app/wiring.py').read_text()
    assert 'BluetoothCacheSettings.from_config(config)' in source
    assert 'config.get("BT_CACHE.' not in source
    assert "DEFAULTS['BT_CACHE']" not in source and 'DEFAULTS["BT_CACHE"]' not in source
    cache_source = (ROOT / 'bluetooth/cache.py').read_text()
    assert 'config.get' not in cache_source and 'os.environ' not in cache_source
    assert cache_source.count('DEFAULTS[') == 0 and 'config.defaults' not in cache_source

