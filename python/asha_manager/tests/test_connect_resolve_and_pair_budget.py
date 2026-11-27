"""N Connect path-resolution attempts and the automatic Pair caller budget.

The native backend runs as an isolated copy over the recording dbus stub; the
proxy is an inert facade (DBUS.AGENT=true, external context) with a fake worker.
No bus, Bluetooth or radio operation runs.
"""
import importlib.util
import os
import sys
import threading
import time
from unittest.mock import Mock, patch

import pytest

from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import DBusOperationSettings, DBusPathCacheSettings
from test_configuration_rewiring import ROOT, config
from _bluez_stub import _install_dbus_stub

MAC = 'AA:BB:CC:DD:EE:FF'
LATE = AssertionError('late configuration read')
UNKNOWN = 'org.freedesktop.DBus.Error.UnknownObject'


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
            'asha_manager.bluetooth.backend._resolve_pair_test', ROOT / 'bluetooth/backend/dbus.py')
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        yield module


def connecting(native, outcomes, attempts=None, paths=None):
    """A native interface whose Connect replies follow `outcomes` (None = success)."""
    data = {'AGENT': True}
    if attempts is not None:
        data['CONNECT_PATH_RESOLVE_ATTEMPTS'] = attempts
    iface = native.BluezDBusInterface(config({'DBUS': data}), Mock())
    iface.bus = Mock()
    iface._adapter_is_ready = Mock(return_value=True)
    iface.resolve_device_path = Mock(side_effect=paths or (lambda mac: '/dev/%d' % iface.resolve_device_path.call_count))
    replies = iter(outcomes)
    device = Mock()

    def connect(timeout):
        outcome = next(replies)
        if outcome is not None:
            raise native.dbus.exceptions.DBusException(outcome, outcome + ': reply')
    device.Connect.side_effect = connect
    iface._trace_iface = Mock(return_value=device)
    return iface, device


# ------------------------------------------------------------------ Connect path-resolution attempts
def test_one_attempt_performs_one_connect_and_drops_the_missing_path(native):
    iface, device = connecting(native, [UNKNOWN], attempts=1)
    iface._device_paths[MAC.lower()] = '/dev/1'
    with patch.object(ConfigResolver, 'get', side_effect=LATE):
        assert iface.connect_device(MAC) is False
    assert device.Connect.call_count == 1 and iface.resolve_device_path.call_count == 1
    assert MAC.lower() not in iface._device_paths  # the stale object path is forgotten


@pytest.mark.parametrize('attempts', [3, 5, 10])
def test_every_configured_attempt_is_used_while_the_object_stays_missing(native, attempts):
    iface, device = connecting(native, [UNKNOWN] * attempts, attempts=attempts)
    with patch.object(ConfigResolver, 'get', side_effect=LATE):
        assert iface.connect_device(MAC) is False
    assert device.Connect.call_count == attempts == iface.resolve_device_path.call_count


@pytest.mark.parametrize('failures', [0, 1, 2])
def test_success_stops_further_attempts(native, failures):
    iface, device = connecting(native, [UNKNOWN] * failures + [None], attempts=5)
    assert iface.connect_device(MAC) is True
    assert device.Connect.call_count == failures + 1 == iface.resolve_device_path.call_count
    timeouts = {call.kwargs['timeout'] for call in device.Connect.call_args_list}
    assert timeouts == {DEFAULTS['DBUS']['CONNECT_TIMEOUT']}  # every attempt keeps the same deadline


@pytest.mark.parametrize('error', ['org.bluez.Error.Failed', 'org.freedesktop.DBus.Error.NoReply',
                                   'org.bluez.Error.InProgress', 'org.freedesktop.DBus.Error.AccessDenied'])
def test_unrelated_errors_are_not_retried(native, error):
    iface, device = connecting(native, [error, None], attempts=5)
    iface._device_paths[MAC.lower()] = '/dev/1'
    assert iface.connect_device(MAC) is False
    assert device.Connect.call_count == 1 and iface.resolve_device_path.call_count == 1
    assert iface._device_paths.get(MAC.lower()) == '/dev/1'  # a non-missing error keeps the path


def test_a_device_that_no_longer_resolves_ends_the_operation(native):
    iface, device = connecting(native, [UNKNOWN], attempts=4, paths=['/dev/1', None])
    assert iface.connect_device(MAC) is False
    assert device.Connect.call_count == 1 and iface.resolve_device_path.call_count == 2


def test_default_keeps_the_historical_single_re_resolution(native):
    assert DEFAULTS['DBUS']['CONNECT_PATH_RESOLVE_ATTEMPTS'] == 2
    iface, device = connecting(native, [UNKNOWN, None])
    assert iface._connect_resolve_attempts == 2 and iface.connect_device(MAC) is True
    iface, device = connecting(native, [UNKNOWN, UNKNOWN])
    assert iface.connect_device(MAC) is False and device.Connect.call_count == 2


def test_attempts_are_captured_from_the_validated_profile(native):
    iface, _ = connecting(native, [], attempts=7)
    assert iface._path_settings.connect_path_resolve_attempts == iface._connect_resolve_attempts == 7
    bare = native.BluezDBusInterface.__new__(native.BluezDBusInterface)
    assert getattr(bare, '_connect_resolve_attempts', bare._CONNECT_RESOLVE_ATTEMPTS) == 2  # registry default


# ------------------------------------------------------------------ automatic Pair caller budget
def facade(native, **dbus):
    proxy = native.DbusProxy(config({'DBUS': dict(dbus, AGENT=True)}), Mock(), external_context=True)
    proxy._startup_ready = True
    return proxy


@pytest.mark.parametrize('values,deadline,wait', [
    ({}, 10.0, 15.0),                                                     # defaults: unchanged 15 s caller wait
    ({'PAIR_TIMEOUT': 20.0}, 20.0, 25.0),                                 # no longer cut off at CALL_TIMEOUT
    ({'PAIR_TIMEOUT': 20.0, 'PAIR_PROXY_MARGIN': 2.5}, 20.0, 22.5),
    ({'PAIR_TIMEOUT': 1.0, 'CALL_TIMEOUT': 30.0}, 1.0, 30.0)])            # CALL_TIMEOUT stays the floor
def test_pair_caller_wait_covers_the_pair_deadline(native, values, deadline, wait):
    proxy = facade(native, **values)
    proxy._call = Mock()
    with patch.object(ConfigResolver, 'get', side_effect=LATE):
        proxy.pair_device(MAC)
    assert proxy._call.call_args.args == ('pair_device', MAC, deadline)
    assert proxy._call.call_args.kwargs == {'timeout': wait}


def test_an_explicit_pair_deadline_gets_the_same_caller_margin(native):
    proxy = facade(native, PAIR_PROXY_MARGIN=3.0)
    proxy._call = Mock()
    proxy.pair_device(MAC, timeout=40.0)
    assert proxy._call.call_args.args[2] == 40.0 and proxy._call.call_args.kwargs == {'timeout': 43.0}


def worker(proxy, delay):
    """Answers one queued request after `delay` seconds, like a worker blocked in Pair."""
    def run():
        id_, method, args, kwargs = proxy._req_queue.get(timeout=5)
        time.sleep(delay)
        with proxy._lock:
            queue = proxy._result_queues.get(id_)
        if queue is not None:
            queue.put(((method, args), None))
    thread = threading.Thread(target=run, daemon=True)
    thread.start()
    return thread


def test_pair_may_run_past_call_timeout_up_to_its_own_deadline(native):
    proxy = facade(native, CALL_TIMEOUT=0.2, PAIR_TIMEOUT=0.6, PAIR_PROXY_MARGIN=0.2)
    proxy._worker = Mock()
    thread = worker(proxy, 0.45)  # longer than CALL_TIMEOUT, within PAIR_TIMEOUT
    assert proxy.pair_device(MAC) == ('pair_device', (MAC, 0.6))
    thread.join(5)


def test_the_caller_still_stops_at_its_own_budget(native):
    proxy = facade(native, CALL_TIMEOUT=0.2, PAIR_TIMEOUT=0.05, PAIR_PROXY_MARGIN=0.0)
    proxy._worker = Mock()
    thread = worker(proxy, 0.6)
    begin = time.monotonic()
    with pytest.raises(TimeoutError, match=r"'pair_device' timed out after 0\.2s"):
        proxy.pair_device(MAC)
    assert time.monotonic() - begin < 0.55
    thread.join(5)


# ------------------------------------------------------------------ validation and classification
@pytest.mark.parametrize('values,message', [
    ({'PAIR_PROXY_MARGIN': -1}, 'DBUS.PAIR_PROXY_MARGIN: -1 (int); expected >= 0.0'),
    ({'PAIR_PROXY_MARGIN': 'random:1,2'}, 'random:/static: syntax is not supported'),
    ({'CONNECT_PATH_RESOLVE_ATTEMPTS': 0}, 'DBUS.CONNECT_PATH_RESOLVE_ATTEMPTS: 0 (int); expected >= 1'),
    ({'CONNECT_PATH_RESOLVE_ATTEMPTS': 11}, 'DBUS.CONNECT_PATH_RESOLVE_ATTEMPTS: 11 (int); expected <= 10')])
def test_invalid_values_are_preflight_errors(values, message):
    errors = ConfigValidator.validate(config({'DBUS': values}), CONFIG_SCHEMA)
    assert len(errors) == 1 and message in errors[0], errors


def test_direct_profiles_validate_both_settings():
    import threading as threads
    with pytest.raises(ValueError, match='PAIR_PROXY_MARGIN'):
        DBusOperationSettings(pair_proxy_margin=-0.5)
    with pytest.raises(ValueError, match='DBUS.PAIR_TIMEOUT \\+ DBUS.PAIR_PROXY_MARGIN'):
        DBusOperationSettings(pair_proxy_margin=threads.TIMEOUT_MAX - 1)
    for bad in (0, 11, 2.0, True, None):
        with pytest.raises(ValueError, match='CONNECT_PATH_RESOLVE_ATTEMPTS'):
            DBusPathCacheSettings(connect_path_resolve_attempts=bad)
    assert DBusOperationSettings().pair_caller_wait(10.0) == 15.0


def test_precedence_reaches_both_profiles():
    data = {'DBUS': {'PAIR_PROXY_MARGIN': 1.0, 'CONNECT_PATH_RESOLVE_ATTEMPTS': 3}}
    argv = ['--dbus-pair-proxy-margin=2.0', '--dbus-connect-path-resolve-attempts=4']
    assert DBusOperationSettings.from_config(config(data)).pair_proxy_margin == 1.0
    assert DBusPathCacheSettings.from_config(config(data, argv)).connect_path_resolve_attempts == 4
    with patch.dict('os.environ', {'ASHA_DBUS_PAIR_PROXY_MARGIN': '3.5', 'ASHA_DBUS_CONNECT_PATH_RESOLVE_ATTEMPTS': '6'}):
        assert DBusOperationSettings.from_config(config(data, argv)).pair_proxy_margin == 3.5
        assert DBusPathCacheSettings.from_config(config(data, argv)).connect_path_resolve_attempts == 6


@pytest.mark.parametrize('key', ['DBUS.PAIR_PROXY_MARGIN', 'DBUS.CONNECT_PATH_RESOLVE_ATTEMPTS'])
def test_keys_are_session_restart_construction_contracts(key):
    handler = ConfigChangeHandler(Mock(), Mock(), None)
    assert key in ConfigChangeHandler.CONSTRUCTION_KEYS
    assert handler.classify(key) == 'session_restart' and handler.handle_change(key, 1, 2) is False


def test_no_runtime_configuration_reads_or_single_retry_condition_remain():
    source = (ROOT / 'bluetooth/backend/dbus.py').read_text()
    assert '"DBUS.CONNECT_PATH_RESOLVE_ATTEMPTS"' not in source and '"DBUS.PAIR_PROXY_MARGIN"' not in source
    assert 'attempt == 1' not in source and '_CONNECT_RESOLVE_ATTEMPTS = 2' not in source

