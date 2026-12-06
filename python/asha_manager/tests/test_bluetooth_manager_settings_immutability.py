"""BluetoothManagerSettings frozen; raw manager copies validated.

BluetoothManager captured most of its carrier into profiles (trace, worker,
DFU filter, device names, discovery regexes, CLI adapter, latency reset), but
it copied several values raw:
- BT.USE_DBUS, RECONN.SECONDARY_ENABLED and BTP.BLUETOOTHCTL_CMD;
- the automatic volume values;
- the advertisement adapter path/manager interface, and a join timeout read
  from the carrier at shutdown. These overrode the validated
  AdvertisementSettings values.
The first three now go through BluetoothManagerCoreSettings, and the volume
values are carried. The advertisement duplicates are removed:
stop_advertising uses the advertisement's own profile.
"""
import dataclasses
from contextlib import ExitStack
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, patch

import pytest

import asha_manager.bluetooth.manager as manager_module
import asha_manager.bluetooth.scanner as scanner_module
from asha_manager.config.settings import (
    BluetoothManagerCoreSettings, BluetoothManagerSettings, ConnectionVerificationSettings,
)
from asha_manager.core.state import RuntimeState
from test_configuration_rewiring import bootstrap_settings, config, force_fields

FIELDS = tuple(f.name for f in dataclasses.fields(BluetoothManagerSettings))
NONDEFAULT = {
    'BT': {'USE_DBUS': False},
    'BTP': {'BLUETOOTHCTL_CMD': ['btctl', '--plain']},
    'RECONN': {'SECONDARY_ENABLED': False},
    'GATT': {'VOLUME_VALUE': '0x80', 'VOLUME_SEC_VALUE': '0x7f'},
}


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def carrier(data=None, argv=()):
    return bootstrap_settings('bt_manager_settings', config(data, argv))


def build(settings, cfg=None):
    """Real BluetoothManager with heavy collaborators patched; returns (owner, gatt_cls)."""
    cfg = cfg or config()
    context = SimpleNamespace(logger=Mock(), runtime=RuntimeState(), event_bus=Mock(), mode_override=None, config=cfg)
    with ExitStack() as stack:
        mocks = {name: stack.enter_context(patch.object(manager_module, name))
                 for name in ('GattManager', 'AshaMonitor', 'ConnectionMonitor')}
        stack.enter_context(patch.object(manager_module, 'ThreadPoolExecutor', side_effect=lambda **kw: Mock()))
        stack.enter_context(patch.object(scanner_module, 'ThreadPoolExecutor'))
        owner = manager_module.BluetoothManager(
            context, Mock(), Mock(), Mock(manages_runtime_latencies=True), Mock(), Mock(), Mock(), Mock(),
            settings, Mock(),
            scanner_settings=bootstrap_settings('scanner_settings', cfg),
            connector_settings=bootstrap_settings('connector_settings', cfg))
    owner.dbus_lifecycle = None
    return owner, mocks['GattManager']


class Recording:
    def __init__(self, real):
        object.__setattr__(self, '_real', real)
        object.__setattr__(self, 'reads', [])

    def __getattr__(self, name):
        self.reads.append(name)
        return getattr(self._real, name)


# --- carrier ------------------------------------------------------------------

def test_declared_frozen_with_slots_and_duplicates_removed():
    assert BluetoothManagerSettings.__dataclass_params__.frozen
    assert hasattr(BluetoothManagerSettings, '__slots__')
    assert not {'adapter_path', 'ad_manager_iface', 'ad_thread_join_timeout'} & set(FIELDS)
    assert len(FIELDS) == 33


@pytest.mark.parametrize('name', FIELDS)
def test_every_field_rejects_assignment(name):
    settings = carrier()
    with pytest.raises(FrozenInstanceError):
        setattr(settings, name, getattr(settings, name))


def test_collections_are_deep_tuples_isolated_from_the_source():
    cfg = config({'BT': {'INIT_COMMANDS': [['power', 'on'], ['agent', 'on']]}, 'APP': {'PRIMARY_DEVICES': ['L']}})
    settings = bootstrap_settings('bt_manager_settings', cfg)
    cfg._loader._file_data['BT']['INIT_COMMANDS'][0].append('late')
    cfg._loader._file_data['APP']['PRIMARY_DEVICES'].append('late')
    assert settings.init_commands == (('power', 'on'), ('agent', 'on'))
    assert settings.primary_devices == ('L',)

    def mutable(value):
        return isinstance(value, (list, dict, set)) or (isinstance(value, tuple) and any(map(mutable, value)))
    for name in FIELDS:
        assert not mutable(getattr(settings, name)), name


def test_copy_compares_equal_and_hashes():
    settings = carrier()
    assert dataclasses.replace(settings) == settings
    assert hash(dataclasses.replace(settings)) == hash(settings)


# --- snapshot contract, checked structurally ------------------------------------

def test_every_field_is_read_during_construction():
    proxy = Recording(carrier())
    build(proxy)
    assert set(FIELDS) <= set(proxy.reads), sorted(set(FIELDS) - set(proxy.reads))


def test_connect_stop_and_advertising_teardown_read_nothing_from_the_carrier():
    proxy = Recording(carrier(NONDEFAULT))
    owner, _ = build(proxy)
    proxy.reads.clear()
    owner.connect_context.mode_override = None
    owner._on_device_connected(SimpleNamespace(mac='AA:BB:CC:DD:EE:FF'))
    owner._ad_obj, owner._adv_loop, owner._adv_thread = Mock(), Mock(), Mock()
    with patch.object(manager_module, 'stop_advertising'), patch.object(manager_module, 'cached_cmd'):
        owner.stop_advertising()
        owner.stop()
    assert proxy.reads == []


# --- captured core values -------------------------------------------------------

def test_nondefault_values_reach_the_manager():
    owner, _ = build(carrier(NONDEFAULT), config(NONDEFAULT))
    assert owner._use_dbus is False
    assert owner._reconn_secondary_enabled is False
    assert owner._btp_bluetoothctl_cmd == ('btctl', '--plain')
    # Carried as configured (the override normalisation only applies to the ENV selector).
    assert (owner.connect_context.volume_value, owner.connect_context.volume_sec_value) == ('0x80', '0x7f')


def test_show_command_uses_the_captured_argv():
    settings = carrier(NONDEFAULT)
    owner, _ = build(settings)
    force_fields(settings, bluetoothctl_cmd=('changed',))
    assert owner._btp_bluetoothctl_cmd == ('btctl', '--plain')


def test_forced_writes_after_construction_are_ignored():
    settings = carrier(NONDEFAULT)
    owner, _ = build(settings)
    before = (owner._use_dbus, owner._reconn_secondary_enabled, owner._btp_bluetoothctl_cmd,
              owner.connect_context.volume_value, owner.connect_context.volume_sec_value)
    force_fields(settings, use_dbus=True, reconn_secondary_enabled=True, bluetoothctl_cmd=('x',),
                 volume_value='01', volume_sec_value='02')
    assert (owner._use_dbus, owner._reconn_secondary_enabled, owner._btp_bluetoothctl_cmd,
            owner.connect_context.volume_value, owner.connect_context.volume_sec_value) == before


@pytest.mark.parametrize('field,bad,message', [
    ('use_dbus', 'no', 'BT.USE_DBUS requires boolean'),
    ('use_dbus', 1, 'BT.USE_DBUS requires boolean'),
    ('reconn_secondary_enabled', 'false', 'RECONN.SECONDARY_ENABLED requires boolean'),
    ('reconn_secondary_enabled', None, 'RECONN.SECONDARY_ENABLED requires boolean'),
    ('bluetoothctl_cmd', (), 'BTP.BLUETOOTHCTL_CMD requires nonempty string argv without NUL'),
    ('bluetoothctl_cmd', ('',), 'BTP.BLUETOOTHCTL_CMD requires nonempty string argv without NUL'),
    ('bluetoothctl_cmd', ('bt', 'a\0b'), 'BTP.BLUETOOTHCTL_CMD requires nonempty string argv without NUL'),
    ('bluetoothctl_cmd', 'bluetoothctl', 'BTP.BLUETOOTHCTL_CMD requires nonempty string argv without NUL'),
    ('bluetoothctl_cmd', ('bt', 5), 'BTP.BLUETOOTHCTL_CMD requires nonempty string argv without NUL'),
])
def test_invalid_values_refused_before_any_component(field, bad, message):
    settings = carrier()
    force_fields(settings, **{field: bad})
    with ExitStack() as stack:
        gatt = stack.enter_context(patch.object(manager_module, 'GattManager'))
        tracer = stack.enter_context(patch.object(manager_module, 'ConnectTracer'))
        with pytest.raises(ValueError, match=message.replace('.', r'\.')):
            build(settings)
    gatt.assert_not_called()
    tracer.assert_not_called()


def test_rule_shared_with_connection_verification():
    for good in (['bluetoothctl'], ('btctl', '--plain')):
        assert BluetoothManagerCoreSettings(False, True, good, 'ff', 'ff').bluetoothctl_cmd == tuple(good)
        assert ConnectionVerificationSettings.check_argv(good) == tuple(good)
    with pytest.raises(ValueError, match=r'^BTP\.BLUETOOTHCTL_CMD requires nonempty string argv without NUL$'):
        ConnectionVerificationSettings(argv=())


def test_volume_values_use_the_automatic_volume_rule():
    # One hex byte 00..FF, optional 0x.
    assert BluetoothManagerCoreSettings(False, True, ('b',), 'ff', '0x7F').volume_sec_value == '0x7F'
    with pytest.raises(ValueError, match=r'GATT\.VOLUME_VALUE must be one hex byte'):
        BluetoothManagerCoreSettings(False, True, ('b',), 'any', 'ff')
    with pytest.raises(ValueError, match=r'GATT\.VOLUME_SEC_VALUE must be one hex byte'):
        BluetoothManagerCoreSettings(False, True, ('b',), 'ff', 'thing')


# --- advertisement teardown uses the advertisement's own profile ----------------------

def test_stop_advertising_passes_no_carrier_overrides():
    owner, _ = build(carrier())
    ad_obj, loop, thread = Mock(), Mock(), Mock()
    owner._ad_obj, owner._adv_loop, owner._adv_thread = ad_obj, loop, thread
    with patch.object(manager_module, 'stop_advertising') as stop:
        owner.stop_advertising()
    stop.assert_called_once_with(ad_obj, loop, thread, owner.backend)
    assert owner._ad_obj is None


def test_advertisement_profile_owns_the_removed_values():
    from asha_manager.config.settings import AdvertisementSettings
    profile = AdvertisementSettings.from_config(config(
        {'DBUS': {'ADAPTER_PATH': '/org/bluez/hci3', 'AD_MANAGER_IFACE': 'org.bluez.LEAdvertisingManager1'},
         'BT': {'AD_THREAD_JOIN_TIMEOUT': 2.5}}))
    assert (profile.adapter_path, profile.stop_join_timeout) == ('/org/bluez/hci3', 2.5)
    cli = AdvertisementSettings.from_config(config({}, ('--bt-ad-join-timeout', '1.5')))
    assert cli.stop_join_timeout == 1.5


@pytest.mark.parametrize('argv,expected', [(('--no-secondary-reconnect',), False), (('--secondary-reconnect',), True)])
def test_secondary_enabled_cli_reaches_the_captured_gate(argv, expected):
    cfg = config({'RECONN': {'SECONDARY_ENABLED': not expected}}, argv)
    owner, _ = build(bootstrap_settings('bt_manager_settings', cfg), cfg)
    assert owner._reconn_secondary_enabled is expected


def test_manager_reads_only_validated_latency_fields_directly():
    import re
    source = manager_module.__loader__.get_source(manager_module.__name__)
    direct = set(re.findall(r'(?<![\w.])settings\.(\w+)', source))
    assert direct <= {'reset_latency_on_reconnect', 'lat1_default', 'lat2_default'}, direct
    assert 'self.settings.' not in source

