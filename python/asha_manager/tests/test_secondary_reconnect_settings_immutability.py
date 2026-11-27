"""SecondaryReconnectSettings frozen; raw copies validated.

SecondaryReconnectionManager captured most of its carrier into profiles but
copied five values raw: BT.USE_DBUS, APP.RETRY_DELAY, GATT.VOLUME_SEC_ID,
GATT.VOLUME_SEC_VALUE and BTP.CONNECT_CMD (the verb silently became "connect"
when blank). They now go through ReconnectAttemptSettings. It applies the rule
and message of each key's existing owner before the worker pool exists; the
volume value is only carried. The unused ``enabled`` field is removed.
"""
import dataclasses
import math
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, patch

import pytest

import asha_manager.bluetooth.reconnect as rm
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.settings import (
    BluetoothctlCommandProfile, ConnectionDispatchSettings, ConnectionOutcomeSettings, ConnectionWorkerSettings,
    ConnectorDelaySettings, DfuFilterSettings, ReconnectAttemptSettings, ReconnectBackoffSettings,
    ReconnectOperationSettings, SecondaryReconnectSettings,
)
from test_configuration_rewiring import bootstrap_settings, config, force_fields

FIELDS = tuple(f.name for f in dataclasses.fields(SecondaryReconnectSettings))
UUID = '0000abcd-0000-1000-8000-00805f9b34fb'
NONDEFAULT = {
    'APP': {'RETRY_DELAY': 2.5},
    'BT': {'USE_DBUS': False},
    'BTP': {'CONNECT_CMD': 'connect-le'},
    'GATT': {'VOLUME_SEC_ID': UUID, 'VOLUME_SEC_VALUE': '0x80'},
}


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def carrier(data=None, argv=()):
    return bootstrap_settings('reconnect_settings', config(data, argv))


def manager(settings):
    return rm.SecondaryReconnectionManager(settings, Mock(), Mock(), Mock(), Mock())


def attempt_values(owner):
    return (owner._use_dbus, owner._retry_delay, owner._volume_sec_id, owner._volume_sec_value, owner._connect_cmd)


# --- carrier ------------------------------------------------------------------

def test_declared_frozen_with_slots_and_dead_field_removed():
    assert SecondaryReconnectSettings.__dataclass_params__.frozen
    assert hasattr(SecondaryReconnectSettings, '__slots__')
    assert 'enabled' not in FIELDS
    assert len(FIELDS) == 28


@pytest.mark.parametrize('name', FIELDS)
def test_every_field_rejects_assignment(name):
    settings = carrier()
    with pytest.raises(FrozenInstanceError):
        setattr(settings, name, getattr(settings, name))


def test_bt_cmd_is_a_tuple_isolated_from_the_source():
    cfg = config({'BTP': {'BLUETOOTHCTL_CMD': ['btctl', '--plain']}})
    settings = bootstrap_settings('reconnect_settings', cfg)
    cfg._loader._file_data['BTP']['BLUETOOTHCTL_CMD'].append('late')
    assert settings.bt_cmd == ('btctl', '--plain')
    for name in FIELDS:
        assert not isinstance(getattr(settings, name), (list, dict, set)), name


def test_copy_compares_equal_and_hashes():
    settings = carrier()
    assert dataclasses.replace(settings) == settings
    assert hash(dataclasses.replace(settings)) == hash(settings)


def test_every_field_has_exactly_one_capturing_profile():
    verification = {'bt_cmd', 'bt_verify_cmd', 'bt_connected_marker', 'bt_connected_not_marker',
                    'device_not_available_marker'}
    attempt = {'use_dbus', 'retry_delay', 'volume_sec_id', 'volume_sec_value', 'bt_connect_cmd'}
    groups = [
        {f.name for f in dataclasses.fields(ConnectionDispatchSettings)} & set(FIELDS),
        set(ConnectionWorkerSettings.CONFIG_KEYS) & set(FIELDS),
        set(ConnectionOutcomeSettings.CONFIG_KEYS),
        set(ReconnectOperationSettings.CONFIG_KEYS),
        set(DfuFilterSettings.CONFIG_KEYS),
        set(ReconnectBackoffSettings.CONFIG_KEYS),
        verification,
        attempt,
    ]
    assert sum(len(g) for g in groups) == len(FIELDS)
    assert set().union(*groups) == set(FIELDS)


# --- captured attempt values ----------------------------------------------------

def test_nondefault_values_reach_the_manager():
    owner = manager(carrier(NONDEFAULT))
    assert attempt_values(owner) == (False, 2.5, UUID, '0x80', 'connect-le')


def test_forced_writes_after_construction_are_ignored():
    settings = carrier(NONDEFAULT)
    owner = manager(settings)
    before = attempt_values(owner)
    force_fields(settings, use_dbus=True, retry_delay=99.0, volume_sec_id='2a00', volume_sec_value='0x01',
                 bt_connect_cmd='changed')
    assert attempt_values(owner) == before


def test_nondefault_connect_verb_reaches_the_command():
    owner = manager(carrier(NONDEFAULT))
    calls = []

    def run(argv, **kwargs):
        calls.append(list(argv))
        return owner._outcome_settings.bt_connect_marker
    owner._use_async = False
    with patch.object(rm, 'cached_cmd', side_effect=run), patch.object(rm.time, 'sleep'):
        owner._reconnect_attempt('AA:BB:CC:DD:EE:FF', 1)
    assert calls and calls[0][-2:] == ['connect-le', 'AA:BB:CC:DD:EE:FF']


def test_carrier_without_the_defaulted_verb_keeps_the_registered_one():
    profile = ReconnectAttemptSettings.capture(SimpleNamespace(
        use_dbus=False, retry_delay=0.5, volume_sec_id='2a01', volume_sec_value='0xff'))
    assert profile.connect_cmd == DEFAULTS['BTP']['CONNECT_CMD']
    assert ReconnectAttemptSettings.capture(profile) is profile


@pytest.mark.parametrize('field,bad,message', [
    ('use_dbus', 'yes', 'BT.USE_DBUS requires boolean'),
    ('use_dbus', 1, 'BT.USE_DBUS requires boolean'),
    ('use_dbus', None, 'BT.USE_DBUS requires boolean'),
    ('retry_delay', -0.1, 'APP.RETRY_DELAY requires finite nonnegative seconds <= 300.0'),
    ('retry_delay', 300.1, 'APP.RETRY_DELAY requires'),
    ('retry_delay', math.nan, 'APP.RETRY_DELAY requires'),
    ('retry_delay', True, 'APP.RETRY_DELAY requires'),
    ('retry_delay', '1', 'APP.RETRY_DELAY requires'),
    ('volume_sec_id', '0x01', 'GATT.VOLUME_SEC_ID must be a 16/32-bit or canonical 128-bit Bluetooth UUID'),
    ('volume_sec_id', '', 'GATT.VOLUME_SEC_ID'),
    ('volume_sec_id', '12345', 'GATT.VOLUME_SEC_ID'),
    ('volume_sec_id', None, 'GATT.VOLUME_SEC_ID'),
    ('bt_connect_cmd', '', 'BTP.CONNECT_CMD requires nonblank text without NUL'),
    ('bt_connect_cmd', '   ', 'BTP.CONNECT_CMD requires nonblank text without NUL'),
    ('bt_connect_cmd', None, 'BTP.CONNECT_CMD requires nonblank text without NUL'),
    ('bt_connect_cmd', 'con\0nect', 'BTP.CONNECT_CMD requires nonblank text without NUL'),
    ('bt_connect_cmd', 'con\nnect', 'BTP.CONNECT_CMD must be one command line'),
    ('bt_connect_cmd', '\ud800', 'BTP.CONNECT_CMD requires UTF-8 encodable text'),
])
def test_invalid_values_refused_before_the_worker_pool(field, bad, message):
    settings = carrier()
    force_fields(settings, **{field: bad})
    with patch.object(rm, 'ThreadPoolExecutor') as pool, pytest.raises(ValueError, match=message.replace('.', r'\.')):
        manager(settings)
    pool.assert_not_called()


def test_boundaries_accepted():
    for delay in (0, 300, 300.0):
        assert ReconnectAttemptSettings(False, delay, '2a01', '0xff').retry_delay == float(delay)
    for uuid in ('2a01', '0000ABCD', UUID):
        assert ReconnectAttemptSettings(True, 0.0, uuid, '0xff').volume_sec_id == uuid


def test_volume_value_uses_the_automatic_volume_rule():
    # One hex byte 00..FF, optional 0x.
    assert ReconnectAttemptSettings(False, 0.0, '2a01', '0xE0').volume_sec_value == '0xE0'
    with pytest.raises(ValueError, match=r'GATT\.VOLUME_SEC_VALUE must be one hex byte'):
        ReconnectAttemptSettings(False, 0.0, '2a01', 'anything')


# --- shared rules keep the existing owners' messages ---------------------------------

def test_factored_rules_keep_owner_messages():
    with pytest.raises(ValueError, match=r'^APP\.PRE_CONNECT_DELAY requires finite nonnegative seconds <= 60\.0$'):
        ConnectorDelaySettings(pre_connect_delay=61, retry_delay=0)
    with pytest.raises(ValueError, match=r'^APP\.RETRY_DELAY requires finite nonnegative seconds <= 300\.0$'):
        ConnectorDelaySettings(pre_connect_delay=0, retry_delay=-1)
    assert ConnectorDelaySettings(pre_connect_delay=1, retry_delay=2).retry_delay == 2.0
    with pytest.raises(ValueError, match=r'^BTP\.CONNECT_CMD requires nonblank text without NUL$'):
        BluetoothctlCommandProfile(connect_cmd='')
    with pytest.raises(ValueError, match=r'^BTP\.CONNECT_CMD must be one command line$'):
        BluetoothctlCommandProfile(connect_cmd='a\nb')
    with pytest.raises(ValueError, match='GATT.VOLUME_SEC_ID'):
        bootstrap_settings('gatt_settings', config({'GATT': {'VOLUME_SEC_ID': '0x01'}}))


# --- RECONN.SECONDARY_ENABLED keeps reaching its real consumers -----------------------

@pytest.mark.parametrize('argv,expected', [((), True), (('--no-secondary-reconnect',), False),
                                           (('--secondary-reconnect',), True)])
def test_secondary_enabled_cli_reaches_manager_and_connector(argv, expected):
    cfg = config({'RECONN': {'SECONDARY_ENABLED': not expected}} if argv else {}, argv)
    assert bootstrap_settings('bt_manager_settings', cfg).reconn_secondary_enabled is expected
    assert bootstrap_settings('connector_settings', cfg).reconnect_secondary_enabled is expected


def test_manager_no_longer_copies_raw_values():
    import re
    source = rm.__loader__.get_source(rm.__name__)
    for name in ('use_dbus', 'retry_delay', 'volume_sec_id', 'volume_sec_value'):
        assert re.search(r'(?<![\w.])settings\.' + name, source) is None, name
    assert 'getattr(settings, "bt_connect_cmd"' not in source

