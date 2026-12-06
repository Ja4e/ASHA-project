"""DBUS.AGENT and DBUS.POWER_CONTROL through one lifecycle profile.

Every consumer is exercised with both values. The native backend runs as an
isolated copy over the recording dbus stub; processes, startup helpers and the
proxy are mocked. No Bluetooth, D-Bus, radio or process operation runs.
"""
from asha_manager.config.keymap import rewrite_message
import importlib.util
import json
import os
import sys
from contextlib import ExitStack
from types import SimpleNamespace as NS
from unittest.mock import Mock, patch

import pytest

from asha_manager.bluetooth.bluetoothctl import pool as pool_module
from asha_manager.bluetooth.lifecycle import BluetoothDBusLifecycle
from asha_manager.cli import build_cli_parser
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import DBusLifecycleSettings
from asha_manager.app import wiring as bootstrap
from test_configuration_rewiring import ROOT, bootstrap_settings, config
from _bluez_stub import _install_dbus_stub


class Reached(Exception):
    pass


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
            'asha_manager.bluetooth.backend._lifecycle_test', ROOT / 'bluetooth/backend/dbus.py')
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        yield module


def dbus(**values):
    return config({'DBUS': values})


# ------------------------------------------------------------------ profile
def test_defaults_and_precedence():
    profile = DBusLifecycleSettings.from_config(config())
    assert (profile.agent, profile.power_control) == (DEFAULTS['DBUS']['AGENT'], DEFAULTS['DBUS']['POWER_CONTROL']) == (False, False)
    data = {'DBUS': {'AGENT': True, 'POWER_CONTROL': True}}
    assert DBusLifecycleSettings.from_config(config(data)).agent is True
    cli = DBusLifecycleSettings.from_config(config(data, ['--no-dbus-agent', '--no-dbus-power-control']))
    assert (cli.agent, cli.power_control) == (False, False)
    with patch.dict('os.environ', {'ASHA_DBUS_AGENT': 'true', 'ASHA_DBUS_POWER_CONTROL': 'yes'}):
        env = DBusLifecycleSettings.from_config(config(data, ['--no-dbus-agent', '--no-dbus-power-control']))
    assert (env.agent, env.power_control) == (True, True)


@pytest.mark.parametrize('field,bad', [('agent', 'true'), ('agent', 1), ('agent', None),
                                       ('power_control', 'no'), ('power_control', 0),
                                       ('agent_proceed_on_failure', 'false')])
def test_non_boolean_direct_values_are_rejected(field, bad):
    with pytest.raises(ValueError, match=f'DBUS.{field.upper()} requires a boolean'):
        DBusLifecycleSettings(**{field: bad})
    with pytest.raises(ValueError, match='is unsupported'):
        DBusLifecycleSettings(agent_proceed_on_failure=True)


@pytest.mark.parametrize('data,message', [
    ({'DBUS': {'AGENT': 'maybe'}}, "DBUS.AGENT: 'maybe' (str); expected bool; coercion failed"),
    ({'DBUS': {'POWER_CONTROL': 'perhaps'}}, "DBUS.POWER_CONTROL: 'perhaps' (str); expected bool; coercion failed"),
    ({'DBUS': {'AGENT_PROCEED_ON_FAILURE': True}}, 'DBUS.AGENT_PROCEED_ON_FAILURE: True (bool); expected one of [False]')])
def test_preflight_reports_invalid_values_once(data, message):
    errors = ConfigValidator.validate(config(data), CONFIG_SCHEMA)
    assert errors == [rewrite_message(message)], errors


# ------------------------------------------------------------------ consumers of DBUS.AGENT
@pytest.mark.parametrize('agent,called', [(True, 'prepare_bluetooth_os'), (False, 'enable_bluetooth')])
def test_bootstrap_enable_path_follows_the_agent_setting(tmp_path, agent, called):
    path = tmp_path / 'config.json'
    path.write_text(json.dumps({'DBUS': {'AGENT': agent}, 'APP': {'PRIMARY_DEVICES': ['Aid']}}))
    args = build_cli_parser().parse_args(['--config', str(path), '--enable-bluetooth'])
    with ExitStack() as stack:
        mocks = {name: stack.enter_context(patch(f'asha_manager.bluetooth.startup.{name}', side_effect=Reached))
                 for name in ('prepare_bluetooth_os', 'enable_bluetooth')}
        stack.enter_context(patch.object(bootstrap, 'setup_logging'))
        stack.enter_context(patch.object(bootstrap, 'BluetoothctlPool'))
        with pytest.raises(Reached):
            bootstrap.Bootstrap.create(args)
    assert [name for name, mock in mocks.items() if mock.called] == [called]


@pytest.mark.parametrize('agent', [True, False])
def test_proxy_gate_follows_the_agent_setting(native, agent):
    proxy = native.DbusProxy(dbus(AGENT=agent), Mock(), external_context=True)
    assert proxy._lifecycle_settings.agent is agent
    assert (proxy._agent_required, proxy._startup_ready) == (agent, not agent)
    proxy._worker = Mock()
    with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late read')):
        if agent:
            with pytest.raises(RuntimeError, match='Agent1 startup barrier is not complete'):
                proxy._call('get_devices')
        else:
            with pytest.raises(TimeoutError):
                proxy._call('get_devices', timeout=0.01)


@pytest.mark.parametrize('agent,initializes', [(True, False), (False, True)])
def test_native_interface_defers_bluez_work_only_with_the_agent(native, agent, initializes):
    with patch.object(native.BluezDBusInterface, 'initialize_bluez') as initialize:
        iface = native.BluezDBusInterface(dbus(AGENT=agent), Mock())
    assert iface._lifecycle_settings.agent is agent
    assert initialize.called is initializes


@pytest.mark.parametrize('agent', [True, False])
def test_bluetoothctl_pool_defers_process_creation_whether_or_not_the_agent_is_enabled(agent):
    cfg = dbus(AGENT=agent)
    settings = bootstrap_settings('pool_settings', cfg)
    with patch.object(pool_module.BluetoothctlPool, '_new_process', return_value=Mock()) as spawn:
        pool = pool_module.BluetoothctlPool(settings, cfg, Mock())
    assert pool._lifecycle_settings.agent is agent
    assert spawn.call_count == 0 and pool._max > 0     # start() fills the pool, never the constructor


# ------------------------------------------------------------------ lifecycle (AGENT and POWER_CONTROL)
def fake_proxy():
    return NS(glib_mainloop_available=True, start_transport=Mock(), register_lifecycle_agent=Mock(),
              complete_agent_startup=Mock(), unregister_lifecycle_agent=Mock(), power_off_lifecycle=Mock())


@pytest.mark.parametrize('agent,power', [(True, True), (True, False), (False, True), (False, False)])
def test_lifecycle_start_and_disconnect_follow_both_settings(agent, power):
    proxy = fake_proxy()
    lifecycle = BluetoothDBusLifecycle(dbus(AGENT=agent, POWER_CONTROL=power), NS(_proxy=proxy), Mock())
    assert (lifecycle.agent, lifecycle.power, lifecycle.enabled) == (agent, power, agent or power)
    lifecycle.start()
    assert proxy.start_transport.called is (agent or power)
    assert proxy.register_lifecycle_agent.called is agent and proxy.complete_agent_startup.called is agent
    lifecycle.disconnect()
    assert proxy.unregister_lifecycle_agent.called is agent
    assert proxy.power_off_lifecycle.called is power


# ------------------------------------------------------------------ classification and source audit
@pytest.mark.parametrize('key', ['DBUS.AGENT', 'DBUS.POWER_CONTROL'])
def test_keys_are_session_restart_construction_contracts(key):
    handler = ConfigChangeHandler(Mock(), Mock(), None)
    assert key in ConfigChangeHandler.CONSTRUCTION_KEYS
    assert handler.classify(key) == 'session_restart'
    assert handler.handle_change(key, False, True) is False


def test_every_agent_consumer_reads_the_validated_profile():
    for rel in ('app/wiring.py', 'bluetooth/backend/dbus.py', 'bluetooth/bluetoothctl/pool.py',
                'bluetooth/lifecycle.py'):
        source = (ROOT / rel).read_text()
        assert '"DBUS.AGENT"' not in source and "'DBUS.AGENT'" not in source, rel
        assert '"DBUS.POWER_CONTROL"' not in source, rel
        assert 'DBusLifecycleSettings' in source, rel

