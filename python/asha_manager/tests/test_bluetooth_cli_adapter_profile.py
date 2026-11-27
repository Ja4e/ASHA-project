"""bluetoothctl-backend adapter initialization/exit commands and device verbs.

Every command runner is patched; no rfkill, bluetoothctl, Bluetooth or radio operation runs.
"""
import os
from contextlib import ExitStack
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, patch

import pytest

from asha_manager.bluetooth import manager as module, scanner
from asha_manager.bluetooth.backend import bluetoothctl as backend_module
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import (BluetoothCliAdapterSettings as Adapter,
                                          BluetoothctlDeviceCommandSettings as Verbs)
from test_configuration_rewiring import ROOT, bootstrap_settings, config
from test_no_device_startup import invoke
from test_configuration_rewiring import force_fields

ADAPTER_KEYS = tuple(key for key, _hint in Adapter.CONFIG_KEYS.values())
VERB_KEYS = tuple(Verbs.CONFIG_KEYS.values())
MAC = 'AA:BB:CC:DD:EE:FF'


@pytest.fixture(autouse=True)
def environment():
    clean = {k: v for k, v in os.environ.items() if not k.startswith('ASHA_')}
    with patch.dict('os.environ', clean, clear=True):
        yield


def make(bt=None):
    cfg = config({'BT': dict(bt or {})})
    settings = bootstrap_settings('bt_manager_settings', cfg)
    context = SimpleNamespace(logger=Mock(), runtime=Mock(), event_bus=Mock(), mode_override=None, config=cfg)
    with ExitStack() as stack:
        for name in ('GattManager', 'AshaMonitor', 'ConnectionMonitor'):
            stack.enter_context(patch.object(module, name))
        stack.enter_context(patch.object(module, 'ThreadPoolExecutor', side_effect=lambda **kw: Mock()))
        stack.enter_context(patch.object(scanner, 'ThreadPoolExecutor'))
        owner = module.BluetoothManager(context, Mock(), Mock(), Mock(), Mock(), Mock(), Mock(), Mock(), settings, Mock(),
                                        scanner_settings=bootstrap_settings('scanner_settings', cfg),
                                        connector_settings=bootstrap_settings('connector_settings', cfg))
    owner.dbus_lifecycle = None
    owner.asha_monitor._in_partial_restart = False
    return settings, owner


class Clock:
    """Monotonic clock advanced only by the patched sleep."""

    def __init__(self):
        self.now, self.sleeps = 100.0, []

    def monotonic(self):
        return self.now

    def sleep(self, seconds):
        self.sleeps.append(seconds)
        self.now += seconds


def initialize(owner, outputs=('Powered: yes',), pair=False):
    owner.set_pair_mode(pair)
    clock, replies, calls = Clock(), list(outputs), []

    def run(cmd, ttl=None, cmd_settings=None, **kw):
        calls.append(list(cmd))
        return replies.pop(0) if cmd[-1] == owner._bt_show_cmd and replies else (
            outputs[-1] if cmd[-1] == owner._bt_show_cmd else '')
    with patch.object(module, 'cached_cmd', side_effect=run), \
         patch.object(module.time, 'monotonic', clock.monotonic), patch.object(module.time, 'sleep', clock.sleep), \
         patch.object(ConfigResolver, 'get', side_effect=AssertionError('late configuration read')):
        owner.initialize_bluetooth()
    return calls, clock


# ------------------------------------------------------------------ profile
def test_defaults_come_from_the_registry_and_are_immutable_tuples():
    profile = Adapter.from_config(config())
    assert profile == Adapter()
    for name, (key, _hint) in Adapter.CONFIG_KEYS.items():
        section, option = key.split('.')
        expected = DEFAULTS[section][option]
        value = getattr(profile, name)
        if isinstance(expected, list):
            assert value == tuple(tuple(c) if isinstance(c, list) else c for c in expected)
        else:
            assert value == expected
    assert isinstance(profile.init_commands[0], tuple)
    with pytest.raises(FrozenInstanceError):
        profile.show_cmd = 'list'
    assert Verbs.from_config(config()) == Verbs(DEFAULTS['BT']['DISCONNECT_CMD'], DEFAULTS['BT']['REMOVE_CMD'])


@pytest.mark.parametrize('key,values,expected', [
    ('BT.INIT_POLL_INTERVAL', ('0.5', '0.25', '2'), (0.5, 0.25, 2.0)),
    ('BT.SHOW_CMD', ('show-j', 'show-c', 'show-e'), ('show-j', 'show-c', 'show-e')),
    ('BT.POWERED_ON_MARKER', ('On: J', 'On: C', 'On: E'), ('On: J', 'On: C', 'On: E')),
    ('BT.AGENT_OFF_CMD', (['j', 'off'], '["c", "off"]', '["e", "off"]'), (('j', 'off'), ('c', 'off'), ('e', 'off'))),
    ('BT.INIT_COMMANDS', ([['j']], '[["c", "1"]]', '[["e"], ["e2"]]'), ((('j',),), (('c', '1'),), (('e',), ('e2',)))),
], ids=lambda v: v if isinstance(v, str) else '')
def test_env_cli_json_precedence_reaches_the_profile(key, values, expected):
    field = next(name for name, (k, _h) in Adapter.CONFIG_KEYS.items() if k == key)
    json_value, cli_value, env_value = values
    data = {'BT': {key.split('.')[1]: json_value}}
    argv = ['--' + key.lower().replace('.', '-').replace('_', '-') + '=' + cli_value]
    assert getattr(Adapter.from_config(config(data)), field) == expected[0]
    assert getattr(Adapter.from_config(config(data, argv)), field) == expected[1]
    with patch.dict('os.environ', {'ASHA_' + key.replace('.', '_'): env_value}):
        assert getattr(Adapter.from_config(config(data, argv)), field) == expected[2]


# ------------------------------------------------------------------ initialization consumer
def test_initialization_runs_the_captured_commands_in_order():
    _settings, owner = make({'INIT_COMMANDS': [['rf', 'u'], ['bt', 'on']], 'NORMAL_AGENT_CMD': ['agent', 'n'],
                             'PAIRABLE_ON_CMD': ['pair', 'on'], 'SHOW_CMD': 'inspect',
                             'POWERED_ON_MARKER': 'State: up'})
    calls, clock = initialize(owner, outputs=('State: up',))
    bt = list(DEFAULTS['BTP']['BLUETOOTHCTL_CMD'])
    assert calls == [['rf', 'u'], ['bt', 'on'], ['agent', 'n'], ['pair', 'on'], bt + ['inspect']]
    assert clock.sleeps == []


def test_pair_mode_runs_the_pair_matrix_instead_of_the_normal_agent():
    _settings, owner = make({'INIT_COMMANDS': [], 'PAIR_INIT_COMMANDS': [['p1'], ['p2', 'x']],
                             'NORMAL_AGENT_CMD': ['never'], 'PAIRABLE_ON_CMD': []})
    calls, _clock = initialize(owner, pair=True)
    assert calls[:2] == [['p1'], ['p2', 'x']] and ['never'] not in calls and len(calls) == 3


def test_empty_optional_commands_and_matrices_run_nothing_but_the_power_check():
    _settings, owner = make({'INIT_COMMANDS': [], 'NORMAL_AGENT_CMD': [], 'PAIRABLE_ON_CMD': []})
    calls, _clock = initialize(owner)
    assert calls == [list(DEFAULTS['BTP']['BLUETOOTHCTL_CMD']) + [DEFAULTS['BT']['SHOW_CMD']]]


def test_marker_poll_interval_and_deadline_are_the_captured_values():
    _settings, owner = make({'INIT_POLL_INTERVAL': 0.4, 'INIT_POWERED_TIMEOUT': 1.0, 'POWERED_ON_MARKER': 'UP',
                             'INIT_COMMANDS': [], 'NORMAL_AGENT_CMD': [], 'PAIRABLE_ON_CMD': []})
    calls, clock = initialize(owner, outputs=('down',))
    # Checks at 0, 0.4, 0.8 and the clipped final check at the 1.0 deadline.
    assert clock.sleeps == pytest.approx([0.4, 0.4, 0.2]) and len(calls) == 4
    owner.logger.warning.assert_called_once_with('Adapter not powered on; continuing')


def test_marker_seen_stops_polling_and_zero_timeout_checks_once():
    _settings, owner = make({'INIT_POWERED_TIMEOUT': 5, 'INIT_COMMANDS': [], 'NORMAL_AGENT_CMD': [],
                             'PAIRABLE_ON_CMD': []})
    calls, clock = initialize(owner, outputs=('off', 'off', 'Powered: yes'))
    assert len(calls) == 3 and clock.sleeps == [1.0, 1.0]
    owner.logger.warning.assert_not_called()
    _settings, owner = make({'INIT_POWERED_TIMEOUT': 0, 'INIT_COMMANDS': [], 'NORMAL_AGENT_CMD': [],
                             'PAIRABLE_ON_CMD': []})
    calls, clock = initialize(owner, outputs=('off',))
    assert len(calls) == 1 and clock.sleeps == []


def test_carrier_and_source_edits_after_construction_do_not_reach_the_owner():
    settings, owner = make({'INIT_COMMANDS': [['first']], 'NORMAL_AGENT_CMD': [], 'PAIRABLE_ON_CMD': []})
    show = list(settings.bluetoothctl_cmd) + ['show']
    # Frozen tuple carrier: replacements instead of in-place edits.
    force_fields(settings, init_commands=settings.init_commands + (('injected',),))
    force_fields(settings, init_commands=((*settings.init_commands[0], '--changed'),) + settings.init_commands[1:])
    force_fields(settings, show_cmd='changed', powered_on_marker='changed')
    force_fields(settings, bluetoothctl_cmd=settings.bluetoothctl_cmd + ('--changed',))
    calls, _clock = initialize(owner)
    assert calls == [['first'], show]
    assert DEFAULTS['BTP']['BLUETOOTHCTL_CMD'] == ['bluetoothctl']


# ------------------------------------------------------------------ exit consumer
@pytest.mark.parametrize('partial', [False, True])
def test_exit_commands_are_the_captured_values(partial):
    settings, owner = make({'AGENT_OFF_CMD': ['a', 'off'], 'POWER_OFF_CMD': ['p', 'off'],
                            'PAIRABLE_OFF_CMD': ['x', 'off']})
    force_fields(settings, agent_off_cmd=settings.agent_off_cmd + ('changed',))
    owner._disconnect_on_exit, owner._use_dbus = True, False
    owner.asha_monitor._in_partial_restart = partial
    with patch.object(module, 'cached_cmd') as run:
        owner.stop()
    ran = [list(c.args[0]) for c in run.call_args_list]
    assert ran == ([] if partial else [['a', 'off'], ['p', 'off'], ['x', 'off']])


def test_empty_exit_commands_are_skipped():
    _settings, owner = make({'AGENT_OFF_CMD': [], 'POWER_OFF_CMD': [], 'PAIRABLE_OFF_CMD': []})
    owner._disconnect_on_exit, owner._use_dbus = True, False
    with patch.object(module, 'cached_cmd') as run:
        owner.stop()
    run.assert_not_called()


def test_invalid_carrier_values_are_rejected_before_manager_resources():
    settings = bootstrap_settings('bt_manager_settings', config())
    force_fields(settings, init_poll_interval=0)
    with patch.object(module, 'ThreadPoolExecutor') as pools, patch.object(module, 'GattManager') as gatt, \
         pytest.raises(ValueError, match='BT.INIT_POLL_INTERVAL'):
        module.BluetoothManager(SimpleNamespace(logger=Mock()), Mock(), Mock(), Mock(), Mock(), Mock(), Mock(),
                                Mock(), settings, Mock())
    pools.assert_not_called()
    gatt.assert_not_called()


# ------------------------------------------------------------------ device verbs
def test_backend_device_verbs_are_captured_once():
    cfg = config({'BT': {'DISCONNECT_CMD': 'drop', 'REMOVE_CMD': 'forget'}})
    owner = backend_module.BluetoothctlBackend(Mock(), Mock(), cfg, Mock())
    with patch.object(backend_module, 'cached_cmd') as run, \
         patch.object(ConfigResolver, 'get', side_effect=AssertionError('late configuration read')):
        owner.disconnect(MAC)
        owner.remove(MAC)
    bt = list(DEFAULTS['BTP']['BLUETOOTHCTL_CMD'])
    assert [c.args[0] for c in run.call_args_list] == [bt + ['drop', MAC], bt + ['forget', MAC]]


def test_invalid_device_verb_is_rejected_at_backend_construction():
    with pytest.raises(ValueError, match='BT.REMOVE_CMD'):
        backend_module.BluetoothctlBackend(Mock(), Mock(), config({'BT': {'REMOVE_CMD': ' '}}), Mock())


# ------------------------------------------------------------------ validation
INVALID = [
    ({'INIT_POLL_INTERVAL': 0}, 'BT.INIT_POLL_INTERVAL: 0 (int); expected > 0.0'),
    ({'INIT_POLL_INTERVAL': -1}, 'BT.INIT_POLL_INTERVAL: -1 (int); expected > 0.0'),
    ({'INIT_POWERED_TIMEOUT': -0.5}, 'BT.INIT_POWERED_TIMEOUT: -0.5 (float); expected >= 0.0'),
    ({'POWERED_ON_MARKER': ''}, 'BT.POWERED_ON_MARKER requires nonblank single-line text without NUL'),
    ({'SHOW_CMD': 'show\nlist'}, 'BT.SHOW_CMD requires nonblank single-line text without NUL'),
    ({'INIT_COMMANDS': [[]]}, 'BT.INIT_COMMANDS: [[]] (list); expected list of nonempty command lists'),
    ({'INIT_COMMANDS': [['', 'x']]}, 'BT.INIT_COMMANDS[0] requires a nonblank program name'),
    ({'PAIR_INIT_COMMANDS': [['ok'], ['a\u0000']]}, 'BT.PAIR_INIT_COMMANDS[1] requires string arguments without NUL'),
    ({'AGENT_OFF_CMD': ['  ', 'off']}, 'BT.AGENT_OFF_CMD requires a nonblank program name'),
    ({'PAIRABLE_ON_CMD': ['bt', 3]}, 'BT.PAIRABLE_ON_CMD: [\'bt\', 3] (list); expected list of strings'),
    ({'REMOVE_CMD': ''}, 'BT.REMOVE_CMD requires nonblank single-line text without NUL'),
    ({'DISCONNECT_CMD': 'a\rb'}, 'BT.DISCONNECT_CMD requires nonblank single-line text without NUL'),
]


@pytest.mark.parametrize('values,message', INVALID)
def test_invalid_values_are_reported_once_by_preflight(values, message):
    errors = ConfigValidator.validate(config({'BT': values}), CONFIG_SCHEMA)
    assert len(errors) == 1 and message in errors[0], errors


@pytest.mark.parametrize('values,message', INVALID[::3])
def test_invalid_values_stop_bootstrap_before_any_startup_effect(tmp_path, values, message, capsys):
    code = invoke(tmp_path, {'BT': values, 'APP': {'PRIMARY_DEVICES': ['Aid']}})
    assert code == DEFAULTS['APP']['EXIT_CODE_CONFIG_ERROR']
    assert message in capsys.readouterr().err


@pytest.mark.parametrize('field,bad', [
    ('init_commands', 'rfkill unblock'), ('init_commands', [['ok'], 'bad']), ('normal_agent_cmd', 'agent on'),
    ('pairable_off_cmd', None), ('init_poll_interval', True), ('init_poll_interval', float('nan')),
    ('init_powered_timeout', float('inf')), ('powered_on_marker', None), ('show_cmd', '')])
def test_invalid_direct_values_are_rejected(field, bad):
    with pytest.raises(ValueError):
        Adapter(**{field: bad})


def test_direct_capture_accepts_valid_carriers_and_copies_lists():
    source = SimpleNamespace(init_commands=[['a', 'b']], agent_off_cmd=[], init_powered_timeout=0)
    profile = Adapter.capture(source)
    source.init_commands[0].append('c')
    assert profile.init_commands == (('a', 'b'),) and profile.agent_off_cmd == ()
    assert profile.init_powered_timeout == 0.0 and Adapter.capture(profile) is profile
    with pytest.raises(ValueError):
        Verbs(disconnect_cmd=None)


# ------------------------------------------------------------------ classification and source audit
@pytest.mark.parametrize('key', ADAPTER_KEYS + VERB_KEYS)
def test_keys_are_session_restart_construction_contracts(key):
    handler = ConfigChangeHandler(Mock(), Mock(), None)
    assert key in ConfigChangeHandler.CONSTRUCTION_KEYS
    assert handler.classify(key) == 'session_restart' and handler.handle_change(key, 'a', 'b') is False


def test_no_default_substitution_or_literal_fallback_remains():
    source = (ROOT / 'app/wiring.py').read_text()
    for key in ADAPTER_KEYS + VERB_KEYS:
        section, name = key.split('.')
        assert f"DEFAULTS['{section}']['{name}']" not in source, key
    manager_source = (ROOT / 'bluetooth/manager.py').read_text()
    assert 'getattr(settings, "show_cmd"' not in manager_source and '= settings.init_commands' not in manager_source
    backend_source = (ROOT / 'bluetooth/backend/bluetoothctl.py').read_text()
    assert '"BT.DISCONNECT_CMD"' not in backend_source and '"BT.REMOVE_CMD"' not in backend_source

