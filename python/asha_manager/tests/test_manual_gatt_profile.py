"""One validated GTK.GATT snapshot for every manual owner.

Covers GTK.GATT.VOLUME_VALUE, TRIGGER_MODE, TRIGGER_DURATION and
RESOLUTION_STRATEGY (plus the sibling fields validated in the same
profile).  No radio, native bus, GTK loop or subprocess is used.
"""
import dataclasses
from pathlib import Path
from unittest.mock import Mock, patch

import pytest

import asha_manager.bluetooth.manual_gatt as manual_module
from asha_manager.bluetooth.manual_gatt import ManualGattController
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigLoader, ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import ManualGattSettings
from asha_manager.core.event_bus import EventBus

ROOT = Path(__file__).resolve().parents[2]
MAC = '0A:0B:0C:0D:0E:10'
OWNED = ('GTK.GATT.VOLUME_VALUE', 'GTK.GATT.TRIGGER_MODE', 'GTK.GATT.TRIGGER_DURATION',
         'GTK.GATT.RESOLUTION_STRATEGY')


@pytest.fixture(autouse=True)
def environment(monkeypatch):
    import os
    for key in tuple(os.environ):
        if key.startswith('ASHA_'):
            monkeypatch.delenv(key)


def config(values=None, cli=None):
    data = {'GTK': {'GATT': values or {}}}
    return ConfigResolver(ConfigLoader(cli or {}, file_data=data), DEFAULTS)


def direct(**changes):
    values = {k.lower(): v for k, v in DEFAULTS['GTK']['GATT'].items()}
    values.update(changes)
    return ManualGattSettings(**values)


def controller(values=None, cli=None):
    backend = Mock(); backend.write_manual_characteristic.return_value = True
    devices = Mock(); devices.list_connected.return_value = [(MAC, 'test', 'primary')]
    bus = EventBus(); states = []
    bus.subscribe('ManualGattResult', states.append)
    return ManualGattController(config(values, cli), backend, devices, bus, Mock()), backend, states


def preflight(values):
    return ConfigValidator.validate(config(values), CONFIG_SCHEMA)


# --- defaults and snapshot -------------------------------------------------

def test_registered_defaults_construct_and_are_frozen():
    settings = ManualGattSettings.from_config(config())
    assert settings == direct()
    assert (settings.volume_value, settings.trigger_mode, settings.trigger_duration,
            settings.resolution_strategy) == ('0xff', 'fixed', 0.0, 'fresh_per_write')
    with pytest.raises(dataclasses.FrozenInstanceError):
        settings.trigger_mode = 'increment'
    assert preflight({}) == []


@pytest.mark.parametrize('value', ['0xE0', '0Xe0', 'e0', '00', ' 0x10 '])
def test_volume_value_accepts_one_hex_byte(value):
    assert direct(volume_value=value).volume_value == value


@pytest.mark.parametrize('mode', ['fixed', 'increment'])
@pytest.mark.parametrize('strategy', ['fresh_per_write', 'connection_scoped_cache'])
def test_mode_and_strategy_domains(mode, strategy):
    settings = direct(trigger_mode=mode, resolution_strategy=strategy)
    assert (settings.trigger_mode, settings.resolution_strategy) == (mode, strategy)


@pytest.mark.parametrize('duration', [0, 0.0, 0.25, 60, 60.0])
def test_duration_boundaries_accepted(duration):
    assert direct(trigger_duration=duration).trigger_duration == duration


# --- validation ------------------------------------------------------------

BAD = [
    ('volume_value', '0x100', 'GTK.GATT.VOLUME_VALUE'),
    ('volume_value', 'E', 'GTK.GATT.VOLUME_VALUE'),
    ('volume_value', '', 'GTK.GATT.VOLUME_VALUE'),
    ('volume_value', 'zz', 'GTK.GATT.VOLUME_VALUE'),
    ('volume_value', 255, 'GTK.GATT.VOLUME_VALUE'),
    ('trigger_mode', 'Fixed', 'GTK.GATT.TRIGGER_MODE'),
    ('trigger_mode', 'constant', 'GTK.GATT.TRIGGER_MODE'),
    ('trigger_mode', '', 'GTK.GATT.TRIGGER_MODE'),
    ('trigger_duration', -0.01, 'GTK.GATT.TRIGGER_DURATION'),
    ('trigger_duration', 60.01, 'GTK.GATT.TRIGGER_DURATION'),
    ('trigger_duration', float('nan'), 'GTK.GATT.TRIGGER_DURATION'),
    ('trigger_duration', float('inf'), 'GTK.GATT.TRIGGER_DURATION'),
    ('trigger_duration', True, 'GTK.GATT.TRIGGER_DURATION'),
    ('trigger_duration', '1', 'GTK.GATT.TRIGGER_DURATION'),
    ('resolution_strategy', 'cache', 'GTK.GATT.RESOLUTION_STRATEGY'),
    ('resolution_strategy', 'FRESH_PER_WRITE', 'GTK.GATT.RESOLUTION_STRATEGY'),
    ('allow', 1, 'GTK.GATT.ALLOW'),
    ('volume_id', '12345', 'GTK.GATT.VOLUME_ID'),
    ('volume_sec_id', '0000180f', 'GTK.GATT.VOLUME_SEC_ID'),
    ('frequency_int', 0, 'GTK.GATT.FREQUENCY_INT'),
    ('frequency_int', 101, 'GTK.GATT.FREQUENCY_INT'),
    ('frequency_int', 2.0, 'GTK.GATT.FREQUENCY_INT'),
    ('write_timeout', 0.09, 'GTK.GATT.WRITE_TIMEOUT'),
    ('write_timeout', 61, 'GTK.GATT.WRITE_TIMEOUT'),
    ('read_timeout', 0.0, 'GTK.GATT.READ_TIMEOUT'),
    ('read_timeout', float('nan'), 'GTK.GATT.READ_TIMEOUT'),
]


@pytest.mark.parametrize('field,value,key', BAD)
def test_invalid_direct_values_rejected_with_key(field, value, key):
    with pytest.raises(ValueError, match=key.replace('.', r'\.')):
        direct(**{field: value})


# Config-layer coercion legitimately turns '1' into 1.0 and 2.0 into 2.
PREFLIGHT_BAD = [b for b in BAD if (isinstance(b[1], str) and b[0] != 'trigger_duration')
                 or (b[0] in ('trigger_duration', 'frequency_int') and type(b[1]) in (int, float)
                     and b[1] != 2.0)]


@pytest.mark.parametrize('field,value,key', PREFLIGHT_BAD)
def test_invalid_values_fail_preflight_exactly_once(field, value, key):
    if isinstance(value, float) and value != value:
        value = 'nan'
    errors = preflight({field.upper(): value})
    mentions = [e for e in errors if key in e]
    assert len(mentions) == 1, errors


@pytest.mark.parametrize('values,key', [({'VOLUME_VALUE': '0x1FF'}, 'VOLUME_VALUE'),
                                        ({'VOLUME_VALUE': 'zz'}, 'VOLUME_VALUE')])
def test_profile_only_errors_are_prefixed(values, key):
    errors = preflight(values)
    assert f'Manual GTK GATT policy: GTK.GATT.{key}' in ' | '.join(errors), errors


def test_invalid_volume_value_now_fails_at_controller_construction_before_executor():
    with patch.object(manual_module, 'ThreadPoolExecutor') as executor:
        with pytest.raises(ValueError, match='GTK.GATT.VOLUME_VALUE'):
            controller({'VOLUME_VALUE': '0x1FF'})
    executor.assert_not_called()


@pytest.mark.parametrize('values', [{'TRIGGER_MODE': 'burst'}, {'TRIGGER_DURATION': 61},
                                    {'RESOLUTION_STRATEGY': 'cache'}])
def test_invalid_owned_values_fail_controller_construction(values):
    with patch.object(manual_module, 'ThreadPoolExecutor') as executor:
        with pytest.raises(ValueError, match='GTK.GATT'):
            controller(values)
    executor.assert_not_called()


# --- non-default consumers -------------------------------------------------

def test_non_default_volume_value_is_the_empty_request_payload():
    ctl, backend, states = controller({'VOLUME_VALUE': '0x3c'})
    try:
        ctl.start()
        ctl.submit('', 7).result(2)
        backend.write_manual_characteristic.assert_called_once_with(
            MAC, DEFAULTS['GTK']['GATT']['VOLUME_ID'], '0x3c', timeout=4.0)
        assert states[-1].state == 'completed'
    finally:
        ctl.shutdown()


def test_explicit_request_overrides_configured_volume_value():
    ctl, backend, _ = controller({'VOLUME_VALUE': '0x3c'})
    try:
        ctl.start()
        ctl.submit('0xE0', 1).result(2)
        assert backend.write_manual_characteristic.call_args.args[2] == '0xE0'
    finally:
        ctl.shutdown()


def test_invalid_request_still_reported_not_raised():
    ctl, backend, states = controller()
    try:
        ctl.start()
        assert ctl.submit('0x100', 3) is None
        assert states[-1].state == 'failed' and 'one hex byte' in states[-1].message
        backend.write_manual_characteristic.assert_not_called()
    finally:
        ctl.shutdown()


@pytest.mark.parametrize('mode,expected', [('fixed', [.3, .3]), ('increment', [.3, .6])])
def test_cli_trigger_mode_and_duration_drive_delays(mode, expected):
    ctl, backend, _ = controller({'FREQUENCY_INT': 2},
                                 cli={'gtk_gatt_trigger_mode': mode, 'gtk_gatt_trigger_duration': .3})
    cancel = Mock(); cancel.is_set.return_value = False; cancel.wait.return_value = False
    try:
        ctl._run([(MAC, 'test', 'primary')], ctl._settings(), '0xE1', 1, cancel)
        assert [c.args[0] for c in cancel.wait.call_args_list] == pytest.approx(expected)
        assert backend.write_manual_characteristic.call_count == 2
    finally:
        ctl.shutdown()


def test_snapshot_is_taken_once_at_construction():
    cfg = config({'TRIGGER_MODE': 'increment'})
    with patch.object(ManualGattSettings, 'from_config', wraps=ManualGattSettings.from_config) as spy:
        ctl = ManualGattController(cfg, Mock(), Mock(), EventBus(), Mock())
        try:
            for _ in range(3):
                assert ctl._settings().trigger_mode == 'increment'
        finally:
            ctl.shutdown()
    assert spy.call_count == 1


def test_valid_volume_shares_profile_grammar():
    for value in ('0xE0', 'e0', '0x100', 'E', '', None):
        expected = isinstance(value, str) and value.strip() == value and \
            __import__('re').fullmatch(ManualGattSettings.VOLUME_PATTERN, value) is not None
        assert ManualGattController.valid_volume(value) is expected


# --- classification and sources --------------------------------------------

@pytest.mark.parametrize('key', OWNED)
def test_owned_keys_are_session_restart(key):
    assert ConfigChangeHandler(Mock(), Mock(), None).classify(key) == 'session_restart'


def test_preflight_carries_manual_profile_and_controller_delegates():
    loader = (ROOT / 'asha_manager/config/loader.py').read_text()
    assert 'ManualGattSettings.from_config(resolver)' in loader
    source = (ROOT / 'asha_manager/bluetooth/manual_gatt.py').read_text()
    assert 'Invalid GTK.GATT' not in source
    assert 'return ManualGattSettings.from_config(self.config)' in source

