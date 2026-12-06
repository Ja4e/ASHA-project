"""Native D-Bus operation budgets.

The native backend runs as an isolated copy over the recording dbus stub; the
proxy facade is built with DBUS.AGENT=true, so no worker or bus starts unless a
test starts one with fake threads. No Bluetooth, radio or real bus is used.
"""
from asha_manager.config.keymap import rewrite_message
import ast
import importlib.util
import os
import sys
import threading
import time
import types
from dataclasses import FrozenInstanceError, replace
from types import SimpleNamespace as NS
from unittest.mock import Mock, patch

import pytest

from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import DBUS_REPLY_TIMEOUT_MAX, DBusOperationSettings
from asha_manager.core.events import BackendRestartRequired
from test_configuration_rewiring import ROOT, config
from test_no_device_startup import invoke
from _bluez_stub import _StubSystemBus, _install_dbus_stub

KEYS = ('CALL_TIMEOUT', 'CONNECT_TIMEOUT', 'PAIR_TIMEOUT', 'WORKER_JOIN_TIMEOUT', 'MAINLOOP_START_DELAY',
        'INTERFACE_WAIT_TIMEOUT', 'INTERFACE_WAIT_POLL_INTERVAL', 'CONNECT_PROXY_MARGIN',
        'STARTUP_PROXY_MARGIN', 'AGENT_PROXY_TIMEOUT', 'AGENT_WIRE_TIMEOUT', 'MANUAL_PAIR_PROXY_TIMEOUT',
        'MANUAL_PAIR_WIRE_TIMEOUT', 'ADAPTER_PROPERTY_TIMEOUT', 'DISCOVERY_TIMEOUT', 'POWER_OFF_TIMEOUT',
        'ASYNC_WIRE_TIMEOUT_CAP', 'ASYNC_WIRE_BUDGET_FRACTION')
CUSTOM = {'CALL_TIMEOUT': 7.5, 'CONNECT_TIMEOUT': 12.5, 'PAIR_TIMEOUT': 6.25, 'WORKER_JOIN_TIMEOUT': 1.5,
          'MAINLOOP_START_DELAY': 0.2, 'INTERFACE_WAIT_TIMEOUT': 0.3, 'INTERFACE_WAIT_POLL_INTERVAL': 0.05,
          'CONNECT_PROXY_MARGIN': 2.5, 'STARTUP_PROXY_MARGIN': 3.5, 'AGENT_PROXY_TIMEOUT': 9.0,
          'AGENT_WIRE_TIMEOUT': 4.0, 'MANUAL_PAIR_PROXY_TIMEOUT': 40.0, 'MANUAL_PAIR_WIRE_TIMEOUT': 33.0,
          'ADAPTER_PROPERTY_TIMEOUT': 1.25, 'DISCOVERY_TIMEOUT': 2.75, 'POWER_OFF_TIMEOUT': 3.25,
          'ASYNC_WIRE_TIMEOUT_CAP': 4.5, 'ASYNC_WIRE_BUDGET_FRACTION': 0.4}
LATE = AssertionError('late configuration read')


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
            'asha_manager.bluetooth.backend._budget_test', ROOT / 'bluetooth/backend/dbus.py')
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        yield module


def cfg(**overrides):
    return config({'DBUS': dict(CUSTOM, AGENT=True, **overrides)})


def no_reads():
    return patch.object(ConfigResolver, 'get', side_effect=LATE)


def interface(native, **overrides):
    return native.BluezDBusInterface(cfg(**overrides), Mock())


def recording_interface(native, iface):
    """Replace dbus.Interface so each member call records its timeout."""
    calls = []

    def factory(obj, name):
        return NS(**{member: (lambda *a, _m=member, **k: calls.append((name, _m, k.get('timeout'))))
                     for member in ('Connect', 'Disconnect', 'Pair', 'RegisterAgent', 'Set')})
    return calls, patch.object(native.dbus, 'Interface', side_effect=factory)


# ------------------------------------------------------------------ profile
def test_defaults_come_from_the_registry_and_the_profile_is_frozen():
    profile = DBusOperationSettings.from_config(config())
    for name in DBusOperationSettings.__dataclass_fields__:
        assert getattr(profile, name) == DEFAULTS['DBUS'][name.upper()]
    assert profile == DBusOperationSettings()
    with pytest.raises(FrozenInstanceError):
        profile.call_timeout = 1.0
    assert DBUS_REPLY_TIMEOUT_MAX == 2147483.647


SPECIAL = {'ASYNC_WIRE_BUDGET_FRACTION': (0.4, 0.5, 0.6), 'INTERFACE_WAIT_POLL_INTERVAL': (0.05, 0.1, 0.2),
           'MAINLOOP_START_DELAY': (0.2, 0.3, 0.4),
           # must stay >= the default MANUAL_PAIR_WIRE_TIMEOUT (60)
           'MANUAL_PAIR_PROXY_TIMEOUT': (70.0, 70.5, 70.25)}
PRECEDENCE = [(key,) + SPECIAL.get(key, (CUSTOM[key], CUSTOM[key] + 0.5, CUSTOM[key] + 0.25)) for key in KEYS]


@pytest.mark.parametrize('key,json_value,cli_value,env_value', PRECEDENCE, ids=[row[0] for row in PRECEDENCE])
def test_env_cli_json_precedence_reaches_the_captured_profile(key, json_value, cli_value, env_value):
    field = key.lower()
    data = {'DBUS': {key: json_value}}
    argv = ['--dbus-' + key.lower().replace('_', '-') + '=' + str(cli_value)]
    assert getattr(DBusOperationSettings.from_config(config(data)), field) == json_value
    assert getattr(DBusOperationSettings.from_config(config(data, argv)), field) == cli_value
    with patch.dict('os.environ', {'ASHA_DBUS_' + key: str(env_value)}):
        assert getattr(DBusOperationSettings.from_config(config(data, argv)), field) == env_value


# ------------------------------------------------------------------ proxy facade
def test_proxy_captures_every_budget_once(native):
    proxy = native.DbusProxy(cfg(), Mock())
    assert proxy._op_settings == DBusOperationSettings.from_config(cfg())
    assert (proxy._call_timeout, proxy._worker_join_timeout, proxy._pair_timeout) == (7.5, 1.5, 6.25)
    assert (proxy._mainloop_start_delay, proxy._interface_wait_timeout,
            proxy._interface_wait_poll_interval) == (0.2, 0.3, 0.05)


@pytest.mark.parametrize('call_timeout,expected', [(7.5, 15.0), (20.0, 20.0)])
def test_proxy_dedicated_caller_budgets_reach_each_call(native, call_timeout, expected):
    proxy = native.DbusProxy(cfg(CALL_TIMEOUT=call_timeout), Mock())
    proxy._call = Mock()
    with no_reads():
        proxy.connect_device('M')
        assert proxy._call.call_args.kwargs['timeout'] == expected  # max(CALL, CONNECT + margin)
        proxy.pair_device('M')
        assert proxy._call.call_args.args == ('pair_device', 'M', 6.25)
        proxy.register_lifecycle_agent()
        assert proxy._call.call_args.kwargs['timeout'] == 9.0
        proxy.unregister_lifecycle_agent()
        assert proxy._call.call_args.kwargs['timeout'] == 9.0
        proxy.manual_pair_device('M')
        assert proxy._call.call_args.kwargs['timeout'] == 40.0
        proxy.complete_agent_startup()
        assert proxy._call.call_args.kwargs['timeout'] == DEFAULTS['DBUS']['STARTUP_TIMEOUT'] + 3.5


def test_default_call_budget_bounds_the_caller_wait(native):
    proxy = native.DbusProxy(cfg(CALL_TIMEOUT=0.2), Mock())
    proxy._startup_ready = True  # past the Agent1 gate
    proxy._worker = Mock()  # a transport that never answers
    begin = time.monotonic()
    with no_reads(), pytest.raises(TimeoutError, match=r"'get_devices' timed out after 0\.2s"):
        proxy.get_devices()
    assert 0.15 <= time.monotonic() - begin < 3.0


def test_interface_wait_uses_the_configured_timeout_and_poll(native):
    proxy = native.DbusProxy(cfg(), Mock())
    polls = []
    real_is_set = proxy._init_failed.is_set
    proxy._init_failed = NS(is_set=lambda: polls.append(1) or real_is_set(), set=lambda: None)
    begin = time.monotonic()
    with no_reads():
        assert proxy.wait_for_interface() is None
    elapsed = time.monotonic() - begin
    assert 0.25 <= elapsed < 2.0
    assert 3 <= len(polls) <= 12  # about 0.3 / 0.05; the 0.01 default would poll ~30 times


def test_stop_joins_worker_and_loop_with_the_configured_budget(native):
    proxy = native.DbusProxy(cfg(), Mock())
    proxy._worker = Mock(is_alive=Mock(return_value=False))
    proxy._glib_loop = Mock()
    proxy._glib_loop_thread = Mock(is_alive=Mock(side_effect=[True, False]))
    with no_reads():
        proxy.stop()
    proxy._worker.join.assert_called_once_with(timeout=1.5)
    proxy._glib_loop_thread.join.assert_called_once_with(timeout=1.5)


def test_mainloop_start_delay_is_the_settle_sleep_after_starting_the_loop(native):
    proxy = native.DbusProxy(cfg(), Mock())
    started, sleeps = [], []

    class FakeThread:
        def __init__(self, target=None, daemon=None, name=None):
            self.target, self.name = target, name or 'fake'

        def start(self):
            started.append(self.name)

    fake_threading = types.SimpleNamespace(**{n: getattr(threading, n) for n in dir(threading) if not n.startswith('__')})
    fake_threading.Thread = FakeThread
    fake_time = types.SimpleNamespace(monotonic=time.monotonic, sleep=sleeps.append)
    with patch.object(native, 'HAS_GLIB_MAINLOOP', True), \
         patch.object(native, 'GLib', NS(MainLoop=lambda: NS(run=lambda: None, quit=lambda: None)), create=True), \
         patch.object(native, 'threading', fake_threading), patch.object(native, 'time', fake_time), no_reads():
        proxy._start_transport()
    assert sleeps == [0.2]
    assert started == ['dbus-mainloop', 'fake']  # loop thread, then worker


def test_invalid_budgets_are_rejected_before_any_proxy_resource(native):
    with patch.object(native.queue, 'Queue') as make_queue:
        with pytest.raises(ValueError, match='AGENT_PROXY_TIMEOUT must be at least DBUS.AGENT_WIRE_TIMEOUT'):
            native.DbusProxy(cfg(AGENT_PROXY_TIMEOUT=3.0), Mock())
    make_queue.assert_not_called()
    with pytest.raises(ValueError, match='STARTUP_TIMEOUT \\+ DBUS.STARTUP_PROXY_MARGIN'):
        native.DbusProxy(cfg(STARTUP_PROXY_MARGIN=threading.TIMEOUT_MAX), Mock())


# ------------------------------------------------------------------ worker-side interface
def test_interface_rejects_invalid_budgets_before_the_system_bus(native):
    before = len(_StubSystemBus.sysbus_calls)
    with pytest.raises(ValueError, match='MANUAL_PAIR_PROXY_TIMEOUT must be at least'):
        interface(native, MANUAL_PAIR_WIRE_TIMEOUT=50.0)
    assert len(_StubSystemBus.sysbus_calls) == before


def test_async_reply_deadlines_use_the_captured_budgets(native):
    iface = interface(native)
    calls, recording = recording_interface(native, iface)
    done = Mock()
    with recording, no_reads():
        iface._begin_call(Mock(), 'org.bluez.Device1', 'Connect', (), done)
        iface._begin_call(Mock(), 'org.bluez.Device1', 'Disconnect', (), done)
        iface._begin_call(Mock(), 'org.bluez.Device1', 'Pair', (), done, wire_timeout_override=0.75)
    assert [c[2] for c in calls] == [12.5, 3.0, 0.75]  # CONNECT; min(cap 4.5, 7.5 x 0.4); override
    capped = interface(native, ASYNC_WIRE_TIMEOUT_CAP=2.0)
    calls, recording = recording_interface(native, capped)
    with recording:
        capped._begin_call(Mock(), 'org.bluez.Device1', 'Disconnect', (), done)
    assert calls[0][2] == 2.0


def test_synchronous_connect_and_pair_use_the_captured_deadlines(native):
    iface = interface(native)
    device, props = Mock(), Mock()
    props.Get.return_value = False
    iface.bus = Mock()
    iface._adapter_is_ready = Mock(return_value=True)
    iface.resolve_device_path = Mock(return_value='/dev')
    iface._trace_iface = Mock(side_effect=lambda obj, name: props if name == iface._iface('properties') else device)
    with no_reads():
        assert iface.connect_device('AA:BB:CC:DD:EE:FF') is True
        assert iface.pair_device('AA:BB:CC:DD:EE:FF') is True
    device.Connect.assert_called_once_with(timeout=12.5)
    device.Pair.assert_called_once_with(timeout=6.25)


def test_adapter_discovery_and_power_calls_use_their_budgets(native):
    iface = interface(native)
    adapter = Mock()
    iface.adapter = adapter
    iface._trace_iface = Mock(return_value=adapter)
    iface._get_adapter = Mock(return_value=adapter)
    calls, recording = recording_interface(native, iface)
    with recording, no_reads(), patch.object(native.dbus, 'Boolean', lambda value, variant_level=0: bool(value)):
        iface._adapter_properties()
        iface._discovery.start_method()
        iface._discovery.stop_method()
        iface.power_off_lifecycle()
    adapter.GetAll.assert_called_once_with(iface._iface('adapter'), timeout=1.25)
    adapter.StartDiscovery.assert_called_once_with(timeout=2.75)
    adapter.StopDiscovery.assert_called_once_with(timeout=2.75)
    assert calls == [(iface._iface('properties'), 'Set', 3.25)]


def test_agent_and_manual_pair_submissions_use_their_reply_deadlines(native):
    iface = interface(native)
    iface.bus = Mock()
    iface.bus.get_name_owner.return_value = ':1.5'
    iface._lifecycle_agent = Mock()
    iface._adapter_is_ready = Mock(return_value=True)
    iface._forget_device_path = Mock()
    iface.resolve_device_path = Mock(return_value='/dev')
    iface._trace_iface = Mock(return_value=Mock(GetAll=Mock(return_value={'Paired': False})))
    calls, recording = recording_interface(native, iface)
    with recording, no_reads():
        iface.begin_register_lifecycle_agent(Mock())
        iface.begin_manual_pair_device('AA:BB:CC:DD:EE:FF', Mock())
    assert [(member, timeout) for _name, member, timeout in calls] == [('RegisterAgent', 4.0), ('Pair', 33.0)]


# ------------------------------------------------------------------ validation
INVALID = [
    ({'CALL_TIMEOUT': 0.05}, 'DBUS.CALL_TIMEOUT: 0.05 (float); expected >= 0.1'),
    ({'CALL_TIMEOUT': threading.TIMEOUT_MAX * 2}, f'expected <= {threading.TIMEOUT_MAX}'),
    ({'PAIR_TIMEOUT': 0}, 'DBUS.PAIR_TIMEOUT: 0 (int); expected >= 0.001'),
    ({'PAIR_TIMEOUT': 3e6}, 'expected <= 2147483.647'),
    ({'WORKER_JOIN_TIMEOUT': -1}, 'DBUS.WORKER_JOIN_TIMEOUT: -1 (int); expected >= 0.0'),
    ({'DISCOVERY_TIMEOUT': 3e6}, 'DBUS.DISCOVERY_TIMEOUT: 3000000.0 (float); expected <= 2147483.647'),
    ({'AGENT_WIRE_TIMEOUT': 3e6}, 'expected <= 2147483.647'),
    ({'AGENT_PROXY_TIMEOUT': 2.0}, 'DBUS.AGENT_PROXY_TIMEOUT must be at least DBUS.AGENT_WIRE_TIMEOUT'),
    ({'MANUAL_PAIR_WIRE_TIMEOUT': 70.0}, 'DBUS.MANUAL_PAIR_PROXY_TIMEOUT must be at least DBUS.MANUAL_PAIR_WIRE_TIMEOUT'),
    ({'CONNECT_PROXY_MARGIN': threading.TIMEOUT_MAX - 1}, 'DBUS.CONNECT_TIMEOUT + DBUS.CONNECT_PROXY_MARGIN'),
    ({'STARTUP_PROXY_MARGIN': threading.TIMEOUT_MAX - 1}, 'DBUS.STARTUP_TIMEOUT + DBUS.STARTUP_PROXY_MARGIN'),
    ({'STARTUP_PROXY_MARGIN': -1}, 'DBUS.STARTUP_PROXY_MARGIN: -1 (int); expected >= 0.0'),
    ({'ASYNC_WIRE_BUDGET_FRACTION': 1.5}, 'expected <= 1.0'),
    ({'CALL_TIMEOUT': 'nan'}, 'expected finite'),
    ({'CALL_TIMEOUT': 'random:1,5'}, 'random:/static: syntax is not supported'),
    ({'MAINLOOP_START_DELAY': 6}, 'expected <= 5.0'),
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


def test_invalid_env_and_cli_values_are_preflight_errors():
    with patch.dict('os.environ', {'ASHA_DBUS_AGENT_WIRE_TIMEOUT': '11'}):
        errors = ConfigValidator.validate(config(), CONFIG_SCHEMA)
    assert errors == [rewrite_message('Native D-Bus operation budgets: DBUS.AGENT_PROXY_TIMEOUT must be at least '
                                      'DBUS.AGENT_WIRE_TIMEOUT')]
    errors = ConfigValidator.validate(config(argv=['--dbus-pair-timeout=0']), CONFIG_SCHEMA)
    assert len(errors) == 1 and errors[0].startswith('DBUS.PAIR_TIMEOUT: 0.0 (float); expected >= 0.001'), errors


@pytest.mark.parametrize('field,bad', [
    ('call_timeout', 0), ('call_timeout', float('nan')), ('call_timeout', True), ('call_timeout', None),
    ('call_timeout', threading.TIMEOUT_MAX * 2), ('interface_wait_poll_interval', 0),
    ('worker_join_timeout', -0.1), ('worker_join_timeout', float('inf')), ('mainloop_start_delay', -1),
    ('connect_timeout', 0.0005), ('connect_timeout', DBUS_REPLY_TIMEOUT_MAX * 2), ('pair_timeout', '5'),
    ('advertisement_timeout', 0), ('async_wire_timeout_cap', 10 ** 400), ('async_wire_budget_fraction', 0),
    ('async_wire_budget_fraction', 1.01), ('connect_proxy_margin', -1), ('agent_proxy_timeout', 4.9),
    ('manual_pair_proxy_timeout', 59.0)])
def test_invalid_direct_values_are_rejected(field, bad):
    with pytest.raises(ValueError, match=field.upper()):
        DBusOperationSettings(**{field: bad})


def test_accepted_edges_and_combined_rules():
    edge = DBusOperationSettings(worker_join_timeout=0, mainloop_start_delay=0, connect_proxy_margin=0,
                                 agent_proxy_timeout=5.0, agent_wire_timeout=5.0)
    assert (edge.worker_join_timeout, edge.agent_proxy_timeout) == (0, 5.0)
    assert DBusOperationSettings(connect_timeout=DBUS_REPLY_TIMEOUT_MAX).connect_timeout == DBUS_REPLY_TIMEOUT_MAX
    with pytest.raises(ValueError, match='must leave a reply timeout of at least 0.001'):
        DBusOperationSettings(call_timeout=0.01, async_wire_budget_fraction=0.05)
    profile = DBusOperationSettings()
    profile.check_startup_budget(DEFAULTS['DBUS']['STARTUP_TIMEOUT'])
    with pytest.raises(ValueError):
        replace(profile, startup_proxy_margin=threading.TIMEOUT_MAX - 1).check_startup_budget(20.0)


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


def test_no_per_call_reads_clamps_or_literal_fallbacks_remain():
    source = (ROOT / 'bluetooth/backend/dbus.py').read_text()
    for key in KEYS:
        assert f'"DBUS.{key}"' not in source, key
    assert 'max(0.1' not in source and '_PAIR_TIMEOUT_DEFAULT' not in source
    budget_defaults = {DEFAULTS['DBUS'][key] for key in KEYS}
    tree = ast.parse(source)
    getattr_fallbacks = [node.args[2].value for node in ast.walk(tree)
                         if isinstance(node, ast.Call) and getattr(node.func, 'id', None) == 'getattr'
                         and len(node.args) == 3 and isinstance(node.args[2], ast.Constant)
                         and node.args[2].value in budget_defaults]
    assert getattr_fallbacks == []

