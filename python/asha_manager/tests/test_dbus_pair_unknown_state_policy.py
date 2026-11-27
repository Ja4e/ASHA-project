"""DBUS.PAIR_UNKNOWN_STATE_POLICY: automatic pairing when the pairing state is unknown.

pair_device() reads Device1 Paired and Bonded before Pair().  When a read
fails or times out the pairing state is unknown:

* fail_closed (default): no Pair and a warning; Paired=True still skips when
  only Bonded is unreadable.
* fail_open (explicit opt-in): the earlier behaviour -- Pair as if unpaired,
  including Paired=True with an unreadable Bonded.

Read values (true/false) and a missing Bonded property (BlueZ InvalidArgs
"No such property") are not an unknown state and are decided identically
under both policies.  The setting is captured once by BluezDBusInterface
(session restart) through DBusPairStateSettings.
(The default-policy matrix is also pinned by test_dbus_pair_skip.)
"""
import json
import os
from types import SimpleNamespace as NS
from unittest.mock import Mock, patch

import pytest
from _bluez_stub import _StubDBusException
from test_configuration_rewiring import config
from test_helper_tool_agent_and_codec_settings import isolated_native_backend
from test_text_marker_and_error_policy_settings import interface

from asha_manager.cli import build_cli_parser
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import (
    DBusOperationSettings,
    DBusPairStateSettings,
    configuration_options,
)

KEY = 'DBUS.PAIR_UNKNOWN_STATE_POLICY'
MAC = '0A:0B:0C:0D:0E:10'
FAILED = 'org.freedesktop.DBus.Error.Failed'
NO_REPLY = 'org.freedesktop.DBus.Error.NoReply'
INVALID_ARGS = 'org.freedesktop.DBus.Error.InvalidArgs'
DEADLINE = DBusOperationSettings().default_reply_deadline()


@pytest.fixture
def native():
    """The native D-Bus backend module, isolated over the recording dbus stub."""
    with isolated_native_backend() as module:
        yield module


def failure():
    return _StubDBusException(FAILED, 'boom')


def timeout():
    """What dbus-python raises when a call's reply deadline passes."""
    return _StubDBusException(NO_REPLY, 'Did not receive a reply')


def absent():
    """BlueZ gdbus properties_get for a property the object does not export."""
    return _StubDBusException(INVALID_ARGS, "No such property 'Bonded'")


def no_interface():
    """InvalidArgs that is NOT a missing property: still a read failure."""
    return _StubDBusException(INVALID_ARGS, "No such interface 'org.bluez.Device1'")


class Device:
    """Device1 + Properties proxy: answers Get from `values` (an exception
    instance is raised) and records every Get and Pair."""

    def __init__(self, values):
        self.values = values
        self.reads = []
        self.pairs = 0

    def Get(self, iface_name, prop, timeout=None):
        self.reads.append((prop, timeout))
        value = self.values[prop]
        if isinstance(value, BaseException):
            raise value
        return value

    def Pair(self, timeout=None):
        self.pairs += 1


def run(native, policy, **values):
    iface = interface(native, {} if policy is None else {'PAIR_UNKNOWN_STATE_POLICY': policy})
    device = Device(values)
    iface._trace_iface = lambda obj, name: device
    result = iface.pair_device(MAC)
    warnings = [c.args[0] % c.args[1:] for c in iface.logger.warning.call_args_list]
    return result, device, warnings


SKIP = ('skip', True, None)
PAIR = ('pair', True, None)
NO_PAIR_PAIRED = ('none', False, 'Paired unreadable')
NO_PAIR_BONDED = ('none', False, 'Bonded unreadable')
OPEN_PAIRED = ('pair', True, 'Paired unreadable')
OPEN_BONDED = ('pair', True, 'Bonded unreadable')

# state id -> (Get values, fail_closed outcome, fail_open outcome, properties read)
MATRIX = {
    'paired_true': ({'Paired': True, 'Bonded': False}, SKIP, SKIP, ['Paired', 'Bonded']),
    'bonded_true': ({'Paired': False, 'Bonded': True}, SKIP, SKIP, ['Paired', 'Bonded']),
    'paired_false_bonded_false': ({'Paired': False, 'Bonded': False}, PAIR, PAIR, ['Paired', 'Bonded']),
    'paired_failure': ({'Paired': failure(), 'Bonded': False}, NO_PAIR_PAIRED, OPEN_PAIRED, ['Paired']),
    'paired_timeout': ({'Paired': timeout(), 'Bonded': False}, NO_PAIR_PAIRED, OPEN_PAIRED, ['Paired']),
    'paired_false_bonded_failure': ({'Paired': False, 'Bonded': failure()}, NO_PAIR_BONDED, OPEN_BONDED,
                                    ['Paired', 'Bonded']),
    'paired_false_bonded_timeout': ({'Paired': False, 'Bonded': timeout()}, NO_PAIR_BONDED, OPEN_BONDED,
                                    ['Paired', 'Bonded']),
    'paired_false_bonded_no_interface': ({'Paired': False, 'Bonded': no_interface()}, NO_PAIR_BONDED,
                                         OPEN_BONDED, ['Paired', 'Bonded']),
    'paired_true_bonded_failure': ({'Paired': True, 'Bonded': failure()}, SKIP, OPEN_BONDED, ['Paired', 'Bonded']),
    'paired_true_bonded_timeout': ({'Paired': True, 'Bonded': timeout()}, SKIP, OPEN_BONDED, ['Paired', 'Bonded']),
    'paired_false_bonded_absent': ({'Paired': False, 'Bonded': absent()}, PAIR, PAIR, ['Paired', 'Bonded']),
    'paired_true_bonded_absent': ({'Paired': True, 'Bonded': absent()}, SKIP, SKIP, ['Paired', 'Bonded']),
}


@pytest.mark.parametrize('policy', ['fail_closed', 'fail_open'])
@pytest.mark.parametrize('state', sorted(MATRIX))
def test_policy_matrix(native, policy, state):
    values, closed, opened, reads = MATRIX[state]
    action, expected_result, warning = closed if policy == 'fail_closed' else opened
    result, device, warnings = run(native, policy, **values)
    assert result is expected_result
    assert device.pairs == (1 if action == 'pair' else 0)
    assert device.reads == [(prop, DEADLINE) for prop in reads]
    if warning is None:
        assert warnings == []
    else:
        tail = 'Pair not attempted' if policy == 'fail_closed' else f'attempting Pair ({KEY}=fail_open)'
        assert len(warnings) == 1 and warning in warnings[0] and tail in warnings[0], warnings


def test_default_is_fail_closed(native):
    assert DEFAULTS['DBUS']['PAIR_UNKNOWN_STATE_POLICY'] == 'fail_closed'
    assert DBusPairStateSettings().pair_unknown_state_policy == 'fail_closed'
    assert DBusPairStateSettings.from_config(config()).pair_unknown_state_policy == 'fail_closed'
    # __new__-built instances (no __init__) use the registry default too.
    assert native.BluezDBusInterface._pair_state_settings.pair_unknown_state_policy == 'fail_closed'
    for state in ('paired_failure', 'paired_timeout', 'paired_false_bonded_failure',
                  'paired_false_bonded_timeout'):
        result, device, warnings = run(native, None, **MATRIX[state][0])
        assert (result, device.pairs) == (False, 0), state
        assert 'Pair not attempted' in warnings[0]


@pytest.mark.parametrize('policy', ['fail_closed', 'fail_open'])
def test_known_states_are_decided_the_same_under_both_policies(native, policy):
    for state in ('paired_true', 'bonded_true', 'paired_false_bonded_false',
                  'paired_false_bonded_absent', 'paired_true_bonded_absent'):
        values, closed, opened, _ = MATRIX[state]
        assert closed == opened, state
        result, device, warnings = run(native, policy, **values)
        assert (result, device.pairs, warnings) == (True, 1 if closed[0] == 'pair' else 0, []), state


def test_absence_is_not_classified_as_a_read_failure(native):
    """Under fail_open a Bonded failure/timeout pairs a Paired=True device,
    but a missing Bonded property keeps Paired=True deciding (skip)."""
    for bonded in (failure(), timeout(), no_interface()):
        result, device, _ = run(native, 'fail_open', Paired=True, Bonded=bonded)
        assert device.pairs == 1
    result, device, warnings = run(native, 'fail_open', Paired=True, Bonded=absent())
    assert (result, device.pairs, warnings) == (True, 0, [])
    result, device, warnings = run(native, 'fail_closed', Paired=False, Bonded=absent())
    assert (result, device.pairs, warnings) == (True, 1, [])


def test_setting_catalog_schema_and_direct_validation():
    item = {o.key: o for o in configuration_options()}[KEY]
    assert item.env_name == 'ASHA_DBUS_PAIR_UNKNOWN_STATE_POLICY'
    assert item.cli_flag == '--dbus-pair-unknown-state-policy'
    assert CONFIG_SCHEMA[KEY]['type'] is str
    assert CONFIG_SCHEMA[KEY]['choices'] == ['fail_closed', 'fail_open']
    assert DBusPairStateSettings(pair_unknown_state_policy='fail_open').pair_unknown_state_policy == 'fail_open'
    for bad in ('open', 'FAIL_OPEN', '', True, None):
        with pytest.raises(ValueError, match=KEY):
            DBusPairStateSettings(pair_unknown_state_policy=bad)


def test_invalid_value_is_reported_by_preflight():
    errors = ConfigValidator.validate(config({'DBUS': {'PAIR_UNKNOWN_STATE_POLICY': 'sometimes'}}), CONFIG_SCHEMA)
    assert len(errors) == 1 and KEY in errors[0], errors
    assert ConfigValidator.validate(config({'DBUS': {'PAIR_UNKNOWN_STATE_POLICY': 'fail_open'}}), CONFIG_SCHEMA) == []


def test_env_cli_json_precedence():
    def held(cfg):
        return DBusPairStateSettings.from_config(cfg).pair_unknown_state_policy
    item = {o.key: o for o in configuration_options()}[KEY]
    assert held(config({'DBUS': {'PAIR_UNKNOWN_STATE_POLICY': 'fail_open'}})) == 'fail_open'
    assert vars(build_cli_parser().parse_args([item.cli_flag, 'fail_open']))[
        'dbus_pair_unknown_state_policy'] == 'fail_open'
    cfg = config({'DBUS': {'PAIR_UNKNOWN_STATE_POLICY': 'fail_closed'}}, [item.cli_flag, 'fail_open'])
    assert held(cfg) == 'fail_open'
    with patch.dict('os.environ', {item.env_name: 'fail_closed'}):
        assert held(cfg) == 'fail_closed'


def test_session_restart_classification():
    assert KEY in ConfigChangeHandler.CONSTRUCTION_KEYS
    assert ConfigChangeHandler(Mock(), Mock(), None).classify(KEY) == 'session_restart'


@pytest.mark.parametrize('policy', ['fail_closed', 'fail_open'])
def test_interface_captures_the_policy_once(native, policy):
    iface = interface(native, {'PAIR_UNKNOWN_STATE_POLICY': policy})
    assert iface._pair_state_settings.pair_unknown_state_policy == policy
    device = Device({'Paired': timeout(), 'Bonded': False})
    iface._trace_iface = lambda obj, name: device
    with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late read')):
        iface.pair_device(MAC)
    assert device.pairs == (1 if policy == 'fail_open' else 0)


@pytest.mark.parametrize('policy', ['fail_closed', 'fail_open'])
def test_manual_pairing_unreadable_state_is_unaffected(native, policy):
    """The --manual-pairing pre-submission check keeps its own fail-closed
    'unreadable-state' outcome; the policy only governs pair_device."""
    iface = interface(native, {'PAIR_UNKNOWN_STATE_POLICY': policy})
    iface._service_name = 'org.bluez'

    read_timeout = timeout()

    def get_all(interface_name, **kwargs):
        raise read_timeout

    iface._trace_iface = lambda obj, name: NS(GetAll=get_all)
    outcomes = []
    iface.begin_manual_pair_device(MAC, lambda *a: outcomes.append(a))
    assert outcomes == [('unreadable-state', None)]
    iface._begin_call.assert_not_called()


def load_from_file(tmp_path, data, argv=()):
    """The real start-up path: a JSON file on disk read by Bootstrap._load_config
    (CLI parse, file read, migration, preflight validation)."""
    from asha_manager.app.wiring import Bootstrap
    path = tmp_path / 'config.json'
    path.write_text(json.dumps({'APP': {'PRIMARY_DEVICES': ['Aid']}, **data}))
    return Bootstrap._load_config(build_cli_parser().parse_args(['--config', str(path), *argv]))


def test_real_loading_path_reaches_the_interface(tmp_path, native):
    with patch.dict('os.environ'):
        os.environ.pop('ASHA_DBUS_PAIR_UNKNOWN_STATE_POLICY', None)
        cfg = load_from_file(tmp_path, {'DBUS': {'AGENT': True}})
        assert native.BluezDBusInterface(cfg, Mock())._pair_state_settings.pair_unknown_state_policy == 'fail_closed'
        cfg = load_from_file(tmp_path, {'DBUS': {'AGENT': True, 'PAIR_UNKNOWN_STATE_POLICY': 'fail_open'}})
        iface = native.BluezDBusInterface(cfg, Mock())
        assert iface._pair_state_settings.pair_unknown_state_policy == 'fail_open'
        cfg = load_from_file(tmp_path, {'DBUS': {'AGENT': True, 'PAIR_UNKNOWN_STATE_POLICY': 'fail_open'}},
                             ['--dbus-pair-unknown-state-policy', 'fail_closed'])
        assert native.BluezDBusInterface(cfg, Mock())._pair_state_settings.pair_unknown_state_policy == 'fail_closed'
    # The loaded fail_open interface pairs on a timed-out Paired read.
    iface.bus = Mock()
    iface.resolve_device_path = lambda mac: '/dev0'
    device = Device({'Paired': timeout(), 'Bonded': False})
    iface._trace_iface = lambda obj, name: device
    assert (iface.pair_device(MAC), device.pairs) == (True, 1)


def test_invalid_value_in_the_config_file_stops_startup(tmp_path, capsys):
    with pytest.raises(SystemExit) as exit_info:
        load_from_file(tmp_path, {'DBUS': {'PAIR_UNKNOWN_STATE_POLICY': 'open'}})
    assert exit_info.value.code == DEFAULTS['APP']['EXIT_CODE_CONFIG_ERROR']
    assert KEY in capsys.readouterr().err

