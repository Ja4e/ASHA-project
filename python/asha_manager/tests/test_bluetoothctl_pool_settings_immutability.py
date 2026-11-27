"""BluetoothctlPoolSettings frozen; the pool's raw copies validated.

BluetoothctlPool already captured most of its carrier into five validated
profiles (transaction timing, housekeeping, command profile, pool policy, write
protocol). It still:
- checked BTP.BLUETOOTHCTL_CMD inline with a private copy of the rule;
- copied BTP.CONNECT_MARKER / BTP.ALREADY_CONNECTED_MARKER raw.
Those three now go through BluetoothctlConnectProfile, which reuses the owners'
rules (ConnectionVerificationSettings.check_argv,
ConnectionOutcomeSettings.check_marker). The carrier's select_timeout field was
a dead duplicate: BTP.SELECT_TIMEOUT is a compatibility name resolved into
BTP.GATT_SELECT_TIMEOUT, so it was removed.
"""
import ast
import dataclasses
from dataclasses import FrozenInstanceError
from unittest.mock import Mock, patch

import pytest

from asha_manager.bluetooth.bluetoothctl import pool as module
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import (
    BluetoothctlConnectProfile, BluetoothctlPoolSettings, ConnectionOutcomeSettings, ConnectionVerificationSettings,
)
from test_configuration_rewiring import ROOT, bootstrap_settings, config, force_fields

FIELDS = tuple(f.name for f in dataclasses.fields(BluetoothctlPoolSettings))
TIMING = {'GATT_TIMEOUT': 'static:2', 'GATT_SELECT_TIMEOUT': 'static:1', 'GATT_WRITE_TIMEOUT': 'static:3',
          'ECHO_TIMEOUT': 'static:4', 'WRITE_DELAY': 'static:0'}
NONDEFAULT = dict(TIMING, BLUETOOTHCTL_CMD=['btctl', '--plain'], CONNECT_MARKER='Link up',
                  ALREADY_CONNECTED_MARKER='Link was up')


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def carrier(btp=None, argv=()):
    cfg = config({'BTP': dict(btp or {}), 'DBUS': {'AGENT': True}}, argv)
    return cfg, bootstrap_settings('pool_settings', cfg)


def build(settings, cfg):
    with patch.object(module, 'PersistentProcess', side_effect=lambda *a, **k: Mock()):
        return module.BluetoothctlPool(settings, cfg, Mock())


class Recording:
    def __init__(self, real):
        object.__setattr__(self, '_real', real)
        object.__setattr__(self, 'reads', [])

    def __getattr__(self, name):
        self.reads.append(name)
        return getattr(self._real, name)


def echo_child(owner):
    child = Mock()
    child.send.side_effect = [owner._connect_marker, '', owner._write_success_marker, owner._marker_prefix + '1']
    owner._pool.append(child)
    return child


# --- carrier ------------------------------------------------------------------

def test_declared_frozen_with_slots_and_dead_duplicate_removed():
    params = BluetoothctlPoolSettings.__dataclass_params__
    assert params.frozen and '__slots__' in vars(BluetoothctlPoolSettings)
    assert 'select_timeout' not in FIELDS
    with pytest.raises(TypeError):
        dataclasses.replace(carrier()[1], select_timeout='static:1')


@pytest.mark.parametrize('name', FIELDS)
def test_every_field_rejects_assignment(name):
    settings = carrier()[1]
    with pytest.raises(FrozenInstanceError):
        setattr(settings, name, getattr(settings, name))


def test_argv_stored_as_tuple_isolated_from_the_source_list():
    source = ['btctl', '--plain']
    settings = dataclasses.replace(carrier()[1], bluetoothctl_cmd=source)
    source.append('--mutated')
    assert settings.bluetoothctl_cmd == ('btctl', '--plain')
    assert hash(settings) == hash(dataclasses.replace(settings))


def test_wrong_type_passes_through_to_the_owning_profile():
    cfg, settings = carrier()
    bad = dataclasses.replace(settings, bluetoothctl_cmd='bluetoothctl')
    assert bad.bluetoothctl_cmd == 'bluetoothctl'
    with pytest.raises(ValueError, match='BTP.BLUETOOTHCTL_CMD requires nonempty string argv without NUL'):
        build(bad, cfg)


def test_bootstrap_supplies_exactly_the_carrier_fields():
    tree = ast.parse((ROOT / 'app/wiring.py').read_text())
    call = next(n.value for n in ast.walk(tree) if isinstance(n, ast.Assign)
                and any(isinstance(t, ast.Name) and t.id == 'pool_settings' for t in n.targets))
    assert {k.arg for k in call.keywords} == set(FIELDS)


# --- structural: all reads at construction, none afterwards ------------------------

def test_every_field_read_at_construction_and_nothing_afterwards():
    cfg, settings = carrier(NONDEFAULT)
    proxy = Recording(settings)
    owner = build(proxy, cfg)
    assert set(FIELDS) <= set(proxy.reads), sorted(set(FIELDS) - set(proxy.reads))
    proxy.reads.clear()
    echo_child(owner)
    with patch.object(ConfigResolver, 'get', side_effect=AssertionError('late config read')):
        assert owner.execute('AA:BB:CC:DD:EE:FF', '1234', 'ff')
        child = Mock(); child.communicate.return_value = ('', ''); child.returncode = 0
        with patch.object(module.subprocess, 'Popen', return_value=child):
            assert owner._execute_returncode('AA:BB:CC:DD:EE:FF', '1234', 'ff')
        with patch.object(module, 'PersistentProcess', side_effect=lambda *a, **k: Mock()):
            owner.close_all(permanent=False)
            owner.start()
            owner.close_all(permanent=True)
    assert proxy.reads == []


# --- BluetoothctlConnectProfile ---------------------------------------------------

def test_nondefault_values_reach_the_pool_and_forced_writes_are_ignored():
    cfg, settings = carrier(NONDEFAULT)
    owner = build(settings, cfg)
    assert owner._bt_cmd == ('btctl', '--plain')
    assert (owner._connect_marker, owner._already_connected_marker) == ('Link up', 'Link was up')
    force_fields(settings, connect_marker='changed', already_connected_marker='changed',
                 bluetoothctl_cmd=('changed',))
    child = echo_child(owner)
    assert owner.execute('AA:BB:CC:DD:EE:FF', '1234', 'ff')
    assert child.send.call_args_list[0].kwargs['wait_for'] == 'Link up'
    returncode_child = Mock(); returncode_child.communicate.return_value = ('', ''); returncode_child.returncode = 0
    with patch.object(module.subprocess, 'Popen', return_value=returncode_child) as launch:
        assert owner._execute_returncode('AA:BB:CC:DD:EE:FF', '1234', 'ff')
    assert launch.call_args.args[0][:2] == ['btctl', '--plain']


def test_already_connected_marker_accepts_the_connect_step():
    cfg, settings = carrier(NONDEFAULT)
    owner = build(settings, cfg)
    child = Mock()
    child.send.side_effect = ['Link was up', '', owner._write_success_marker, owner._marker_prefix + '1']
    owner._pool.append(child)
    assert owner.execute('AA:BB:CC:DD:EE:FF', '1234', 'ff')
    child = Mock(); child.send.side_effect = ['something else']
    owner._pool.append(child)
    assert not owner.execute('AA:BB:CC:DD:EE:FF', '1234', 'ff')


@pytest.mark.parametrize('field,key', [('connect_marker', 'BTP.CONNECT_MARKER'),
                                       ('already_connected_marker', 'BTP.ALREADY_CONNECTED_MARKER')])
@pytest.mark.parametrize('bad,message', [('a\0b', 'requires a NUL-free string'), (None, 'requires a NUL-free string'),
                                         (7, 'requires a NUL-free string'), ('\udc80', 'requires valid UTF-8 text')])
def test_invalid_marker_rejected_before_lock_or_child(field, key, bad, message):
    cfg, settings = carrier()
    bad_settings = dataclasses.replace(settings, **{field: bad})
    with patch.object(module.threading, 'Lock') as lock, patch.object(module, 'PersistentProcess') as child:
        with pytest.raises(ValueError, match='^' + key.replace('.', r'\.') + ' ' + message + '$'):
            module.BluetoothctlPool(bad_settings, cfg, Mock())
    lock.assert_not_called(); child.assert_not_called()
    with pytest.raises(ValueError) as outcome:
        ConnectionOutcomeSettings.check_marker(key, bad)
    assert str(outcome.value) == key + ' ' + message


@pytest.mark.parametrize('bad', [[], [''], ['bt', 1], ['bt\0'], None, 'bluetoothctl', ('',)])
def test_invalid_argv_rejected_before_lock_or_child_with_the_shared_message(bad):
    cfg, settings = carrier()
    bad_settings = dataclasses.replace(settings, bluetoothctl_cmd=bad)
    with patch.object(module.threading, 'Lock') as lock, patch.object(module, 'PersistentProcess') as child:
        with pytest.raises(ValueError) as pool_error:
            module.BluetoothctlPool(bad_settings, cfg, Mock())
    lock.assert_not_called(); child.assert_not_called()
    with pytest.raises(ValueError) as shared:
        ConnectionVerificationSettings.check_argv(bad)
    assert str(pool_error.value) == str(shared.value) == 'BTP.BLUETOOTHCTL_CMD requires nonempty string argv without NUL'


def test_file_marker_with_nul_fails_preflight_and_the_pool():
    cfg, settings = carrier({'CONNECT_MARKER': 'a\0b'})
    assert any('BTP.CONNECT_MARKER' in e for e in ConfigValidator.validate(cfg, CONFIG_SCHEMA))
    with pytest.raises(ValueError, match='BTP.CONNECT_MARKER requires a NUL-free string'):
        build(settings, cfg)


def test_connector_only_overlap_rule_not_applied_to_the_pool():
    # The pool does not use BTP.IN_PROGRESS_MARKER, so no overlap check here.
    profile = BluetoothctlConnectProfile(['bt'], 'Attempting to connect', 'Attempting')
    assert profile.bluetoothctl_cmd == ('bt',)
    with pytest.raises(FrozenInstanceError):
        profile.connect_marker = 'x'
    assert BluetoothctlConnectProfile.capture(profile) is profile


def test_empty_success_markers_are_accepted_at_construction():
    cfg, settings = carrier({'CONNECT_MARKER': '', 'ALREADY_CONNECTED_MARKER': ''})
    owner = build(settings, cfg)
    assert (owner._connect_marker, owner._already_connected_marker) == ('', '')


# --- an empty success marker never matches (connector semantics) --------------------------

CM, AM = 'Connection successful', 'already connected'
OUTPUTS = ('Failed to connect: org.bluez.Error.Failed', '', 'Attempting to connect',
           'Connection successful', 'Device is already connected', 'Connection successful; already connected')


def echo_outcome(connect_marker, already_marker, output):
    """(execute result, commands sent) for one echo transaction."""
    cfg, settings = carrier(dict(TIMING, CONNECT_MARKER=connect_marker, ALREADY_CONNECTED_MARKER=already_marker))
    owner = build(settings, cfg)
    child = Mock()
    child.send.side_effect = [output, '', owner._write_success_marker, owner._marker_prefix + '1']
    owner._pool.append(child)
    return owner.execute('AA:BB:CC:DD:EE:FF', '1234', 'ff'), child.send.call_args_list


@pytest.mark.parametrize('connect_marker,already_marker', [('', ''), ('', AM), (CM, ''), (CM, AM)])
@pytest.mark.parametrize('output', OUTPUTS)
def test_connect_step_matches_the_connector_classifier(connect_marker, already_marker, output):
    from asha_manager.bluetooth.connector import OUTCOME_SUCCESS_MARKER, _classify_connect_outcome
    accepted, calls = echo_outcome(connect_marker, already_marker, output)
    expected = _classify_connect_outcome(output, connect_marker=connect_marker,
                                         already_connected_marker=already_marker) == OUTCOME_SUCCESS_MARKER
    assert accepted is expected
    # A rejected connect step stops before selection/write; wait_for is unchanged.
    assert len(calls) == (4 if expected else 1)
    assert calls[0].kwargs['wait_for'] == connect_marker


def test_failed_connect_output_is_rejected_whatever_marker_is_empty():
    failure = 'Failed to connect: org.bluez.Error.Failed'
    for connect_marker, already_marker in (('', ''), ('', AM), (CM, '')):
        accepted, calls = echo_outcome(connect_marker, already_marker, failure)
        assert accepted is False and len(calls) == 1   # no select/write after a failed connect


def test_empty_marker_disables_only_its_own_match():
    assert echo_outcome('', AM, 'Device is already connected')[0] is True
    assert echo_outcome('', AM, 'Connection successful')[0] is False
    assert echo_outcome(CM, '', 'Connection successful')[0] is True
    assert echo_outcome(CM, '', 'Device is already connected')[0] is False
    assert echo_outcome('', '', 'Connection successful; already connected')[0] is False


@pytest.mark.parametrize('source', ['file', 'cli', 'env'])
def test_markers_and_argv_follow_every_source_tier(source):
    if source == 'file':
        cfg, settings = carrier({'CONNECT_MARKER': 'Up', 'BLUETOOTHCTL_CMD': ['bt2']})
    elif source == 'cli':
        cfg, settings = carrier(argv=('--btp-connect-marker', 'Up', '--btp-bluetoothctl-cmd', '["bt2"]'))
    else:
        with patch.dict('os.environ', {'ASHA_BTP_CONNECT_MARKER': 'Up', 'ASHA_BTP_BLUETOOTHCTL_CMD': '["bt2"]'}):
            cfg, settings = carrier()
    owner = build(settings, cfg)
    assert (owner._connect_marker, owner._bt_cmd) == ('Up', ('bt2',))


# --- the removed select_timeout duplicate --------------------------------------------

@pytest.mark.parametrize('data,expected', [({'SELECT_TIMEOUT': 'static:0.3'}, .3),
                                           ({'SELECT_TIMEOUT': 'static:0.3', 'GATT_SELECT_TIMEOUT': 'static:0.6'}, .6)])
def test_compatibility_name_still_reaches_characteristic_selection(data, expected):
    cfg, settings = carrier(dict(TIMING, **data) if 'GATT_SELECT_TIMEOUT' in data
                            else dict({k: v for k, v in TIMING.items() if k != 'GATT_SELECT_TIMEOUT'}, **data))
    owner = build(settings, cfg)
    assert owner._gatt_select_timeout == expected
    child = echo_child(owner)
    assert owner.execute('AA:BB:CC:DD:EE:FF', '1234', 'ff')
    assert child.send.call_args_list[1].kwargs['timeout'] == expected

