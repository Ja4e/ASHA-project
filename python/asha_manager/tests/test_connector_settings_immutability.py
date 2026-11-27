"""BluetoothConnectorSettings frozen; raw connector reads removed.

BluetoothConnector captured most of its carrier into profiles, but:
- BT.USE_DBUS was copied raw;
- BTP.CONNECT_CMD fell back to "connect" when blank;
- RECONN.SECONDARY_ENABLED and GATT.VOLUME_SEC_ID were read from the mutable
  carrier on every post-connect secondary GATT write.
These now go through ConnectorAttemptSettings, validated before the connect
semaphore exists. The unused bt_disconnect_cmd/bt_remove_cmd copies are
removed; BluetoothctlBackend owns those keys.
"""
import dataclasses
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, patch

import pytest

from asha_manager.bluetooth import connector as cm
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.settings import BluetoothConnectorSettings, ConnectorAttemptSettings
from test_configuration_rewiring import bootstrap_settings, config, force_fields
from test_connection_outcome_profile import make_connector
from test_connector_preparation_profile import tail

FIELDS = tuple(f.name for f in dataclasses.fields(BluetoothConnectorSettings))
UUID = '0000abcd-0000-1000-8000-00805f9b34fb'
NONDEFAULT = {
    'BT': {'USE_DBUS': False},
    'BTP': {'CONNECT_CMD': 'connect-le'},
    'GATT': {'VOLUME_SEC_ID': UUID},
    'RECONN': {'SECONDARY_ENABLED': True},
}


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def carrier(data=None, argv=()):
    return bootstrap_settings('connector_settings', config(data, argv))


class Recording:
    """Forwards reads to a real carrier and records each field name."""

    def __init__(self, real):
        object.__setattr__(self, '_real', real)
        object.__setattr__(self, 'reads', [])

    def __getattr__(self, name):
        self.reads.append(name)
        return getattr(self._real, name)


def secondary_write(owner):
    owner.backend = Mock()
    owner.backend.write_characteristic.return_value = True
    tail(owner, 'secondary')
    return owner.backend.write_characteristic


# --- carrier ------------------------------------------------------------------

def test_declared_frozen_with_slots_and_dead_fields_removed():
    assert BluetoothConnectorSettings.__dataclass_params__.frozen
    assert hasattr(BluetoothConnectorSettings, '__slots__')
    assert 'bt_disconnect_cmd' not in FIELDS and 'bt_remove_cmd' not in FIELDS
    assert FIELDS[-1] == 'pair_trust_macs'  # APP.PAIR_TRUST_MACS carrier field
    assert len(FIELDS) == 33


@pytest.mark.parametrize('name', FIELDS)
def test_every_field_rejects_assignment(name):
    settings = carrier()
    with pytest.raises(FrozenInstanceError):
        setattr(settings, name, getattr(settings, name))


def test_bt_cmd_is_a_tuple_isolated_from_the_source():
    cfg = config({'BTP': {'BLUETOOTHCTL_CMD': ['btctl', '--plain']}})
    settings = bootstrap_settings('connector_settings', cfg)
    cfg._loader._file_data['BTP']['BLUETOOTHCTL_CMD'].append('late')
    assert settings.bt_cmd == ('btctl', '--plain')
    for name in FIELDS:
        assert not isinstance(getattr(settings, name), (list, dict, set)), name


def test_copy_compares_equal_and_hashes():
    settings = carrier()
    assert dataclasses.replace(settings) == settings
    assert hash(dataclasses.replace(settings)) == hash(settings)


# --- snapshot contract, checked structurally ------------------------------------

def test_every_field_is_read_during_construction():
    proxy = Recording(carrier())
    make_connector(proxy)
    assert set(FIELDS) <= set(proxy.reads), sorted(set(FIELDS) - set(proxy.reads))


@pytest.mark.parametrize('role', ['primary', 'secondary'])
def test_post_connect_tail_reads_nothing_from_the_carrier(role):
    proxy = Recording(carrier(NONDEFAULT))
    owner = make_connector(proxy)
    proxy.reads.clear()
    owner.backend = Mock()
    tail(owner, role)
    assert proxy.reads == []


# --- captured attempt values ----------------------------------------------------

def test_nondefault_values_reach_the_connector():
    owner = make_connector(carrier(NONDEFAULT))
    assert (owner._use_dbus, owner._connect_cmd) == (False, 'connect-le')
    calls = []
    with patch.object(cm, 'cached_cmd', side_effect=lambda argv, **kw: calls.append(list(argv)) or ''):
        owner._run_connect_cmd('AA:BB:CC:DD:EE:FF', 1.0)
    assert calls[0][-2:] == ['connect-le', 'AA:BB:CC:DD:EE:FF']


@pytest.mark.parametrize('enabled', [True, False])
def test_secondary_write_uses_captured_gate_and_uuid(enabled):
    settings = carrier({**NONDEFAULT, 'RECONN': {'SECONDARY_ENABLED': enabled}})
    owner = make_connector(settings)
    force_fields(settings, reconnect_secondary_enabled=not enabled, gatt_volume_sec_id='2a00')
    write = secondary_write(owner)
    if enabled:
        write.assert_called_once()
        assert write.call_args.args[:2] == ('AA', UUID)
    else:
        write.assert_not_called()


def test_primary_never_gets_the_secondary_write():
    owner = make_connector(carrier(NONDEFAULT))
    owner.backend = Mock()
    tail(owner, 'primary')
    owner.backend.write_characteristic.assert_not_called()


def test_forced_writes_after_construction_are_ignored():
    settings = carrier(NONDEFAULT)
    owner = make_connector(settings)
    force_fields(settings, use_dbus=True, bt_connect_cmd='changed')
    assert (owner._use_dbus, owner._connect_cmd) == (False, 'connect-le')


def test_carrier_without_the_defaulted_verb_keeps_the_registered_one():
    profile = ConnectorAttemptSettings.capture(SimpleNamespace(
        use_dbus=True, reconnect_secondary_enabled=False, gatt_volume_sec_id='2a01'))
    assert profile.connect_cmd == DEFAULTS['BTP']['CONNECT_CMD']
    assert ConnectorAttemptSettings.capture(profile) is profile


@pytest.mark.parametrize('field,bad,message', [
    ('use_dbus', 'yes', 'BT.USE_DBUS requires boolean'),
    ('use_dbus', 0, 'BT.USE_DBUS requires boolean'),
    ('reconnect_secondary_enabled', 'true', 'RECONN.SECONDARY_ENABLED requires boolean'),
    ('reconnect_secondary_enabled', 1, 'RECONN.SECONDARY_ENABLED requires boolean'),
    ('reconnect_secondary_enabled', None, 'RECONN.SECONDARY_ENABLED requires boolean'),
    ('gatt_volume_sec_id', '0x01', 'GATT.VOLUME_SEC_ID must be a 16/32-bit or canonical 128-bit Bluetooth UUID'),
    ('gatt_volume_sec_id', '', 'GATT.VOLUME_SEC_ID'),
    ('gatt_volume_sec_id', None, 'GATT.VOLUME_SEC_ID'),
    ('bt_connect_cmd', '', 'BTP.CONNECT_CMD requires nonblank text without NUL'),
    ('bt_connect_cmd', '  ', 'BTP.CONNECT_CMD requires nonblank text without NUL'),
    ('bt_connect_cmd', 'a\0b', 'BTP.CONNECT_CMD requires nonblank text without NUL'),
    ('bt_connect_cmd', 'a\nb', 'BTP.CONNECT_CMD must be one command line'),
    ('bt_connect_cmd', '\ud800', 'BTP.CONNECT_CMD requires UTF-8 encodable text'),
])
def test_invalid_values_refused_before_the_connect_semaphore(field, bad, message):
    settings = carrier()
    force_fields(settings, **{field: bad})
    with patch.object(cm.threading, 'Semaphore') as semaphore, \
            pytest.raises(ValueError, match=message.replace('.', r'\.')):
        make_connector(settings)
    semaphore.assert_not_called()


def test_same_rules_as_the_reconnect():
    from asha_manager.config.settings import ReconnectAttemptSettings
    for uuid in ('2a01', 'ABCD1234', UUID):
        assert ConnectorAttemptSettings(False, True, uuid).gatt_volume_sec_id == uuid
        assert ReconnectAttemptSettings(False, 0.0, uuid, '0xff').volume_sec_id == uuid
    for verb in ('connect', 'connect-le --x'):
        assert ConnectorAttemptSettings(False, True, '2a01', verb).connect_cmd == verb


# --- RECONN.SECONDARY_ENABLED CLI and removed copies -------------------------------

@pytest.mark.parametrize('argv,expected', [(('--no-secondary-reconnect',), False), (('--secondary-reconnect',), True)])
def test_secondary_enabled_cli_reaches_the_captured_gate(argv, expected):
    owner = make_connector(carrier({'RECONN': {'SECONDARY_ENABLED': not expected}}, argv))
    assert owner._attempt_settings.reconnect_secondary_enabled is expected


def test_disconnect_and_remove_verbs_still_reach_their_owner():
    # The removed connector copies were unused; BluetoothctlBackend's profile owns the keys.
    from asha_manager.config.settings import BluetoothctlDeviceCommandSettings
    profile = BluetoothctlDeviceCommandSettings.from_config(config({'BT': {'DISCONNECT_CMD': 'dc', 'REMOVE_CMD': 'rm'}}))
    assert (profile.disconnect_cmd, profile.remove_cmd) == ('dc', 'rm')


def test_connector_no_longer_reads_the_carrier_directly():
    import re
    source = cm.__loader__.get_source(cm.__name__)
    assert 'self.settings.reconnect_secondary_enabled' not in source
    assert 'self.settings.gatt_volume_sec_id' not in source
    assert re.search(r'(?<![\w.])settings\.use_dbus', source) is None
    assert 'getattr(settings, "bt_connect_cmd"' not in source

