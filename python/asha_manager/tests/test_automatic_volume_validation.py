"""GATT.VOLUME_VALUE / GATT.VOLUME_SEC_VALUE validated at startup.

Rule (user decision): one hex byte, 00..FF, written as exactly two hex digits
0-9/A-F (either case, so the registered default "0xff" stays valid), with an
optional 0x/0X prefix. This is the grammar the environment override already
used. There is no whitespace stripping: the value is written to the device as
configured.

AutomaticVolumeDefaults (the owner, built by preflight and bootstrap) checks
both configured values, even when the environment override replaces them.
The profiles that carry them (GattManagerSettings, ReconnectAttemptSettings,
BluetoothManagerCoreSettings) apply the same rule on direct construction.
"""
from asha_manager.config.keymap import rewrite_message
import dataclasses
import os
from unittest.mock import patch

import pytest

from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.settings import (
    AutomaticVolumeDefaults, BluetoothManagerCoreSettings, GattManagerSettings, ReconnectAttemptSettings,
)
from test_configuration_rewiring import bootstrap_settings, config

KEYS = ('GATT.VOLUME_VALUE', 'GATT.VOLUME_SEC_VALUE')
VALID = ('00', 'ff', 'FF', 'Ff', '0xff', '0XFF', '0xE0', 'e0', '7f', '0x00', '0x0a', '1e')
INVALID = ('', 'f', 'fff', '0x', '0xf', '0xfff', '100', '256', '-1', '0x1g', 'gg', 'zz',
           ' ff', 'ff ', '0x ff', '0xff\n', '0b11', 'x0ff', '00x1', '\uff46\uff46')
NON_STRINGS = (None, 10, 99, 255, 0xFF, b'ff', ['ff'], 1.0, True)  # 10/99 would pass if stringified


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def section(key):
    return key.split('.', 1)[1]


def message(key):
    return key.replace('.', r'\.') + r' must be one hex byte 00\.\.FF \(two hex digits, optional 0x\), e\.g\. 0xff'


# --- the rule -----------------------------------------------------------------

def test_every_byte_value_is_accepted_in_every_spelling():
    for i in range(256):
        for text in (f'{i:02x}', f'{i:02X}', f'0x{i:02x}', f'0X{i:02X}', f'0x{i:02X}'):
            assert AutomaticVolumeDefaults.check_volume('GATT.VOLUME_VALUE', text) == text


@pytest.mark.parametrize('value', VALID)
def test_valid_spellings(value):
    assert AutomaticVolumeDefaults.check_volume('GATT.VOLUME_SEC_VALUE', value) == value


@pytest.mark.parametrize('key', KEYS)
@pytest.mark.parametrize('value', INVALID + NON_STRINGS)
def test_invalid_values_rejected_with_the_key_name(key, value):
    with pytest.raises(ValueError, match='^' + message(key) + '$'):
        AutomaticVolumeDefaults.check_volume(key, value)


def test_registered_defaults_are_valid():
    from asha_manager.config.defaults import DEFAULTS
    for key in KEYS:
        AutomaticVolumeDefaults.check_volume(key, DEFAULTS['GATT'][section(key)])
    defaults = bootstrap_settings('automatic_volume_defaults', config())
    assert (defaults.primary, defaults.secondary) == (DEFAULTS['GATT']['VOLUME_VALUE'], DEFAULTS['GATT']['VOLUME_SEC_VALUE'])


# --- startup: preflight and bootstrap, every source tier ------------------------------

@pytest.mark.parametrize('key', KEYS)
@pytest.mark.parametrize('bad', ['zz', '0x100', ' ff', ''])
def test_file_value_rejected_by_preflight_and_bootstrap(key, bad):
    cfg = config({'GATT': {section(key): bad}})
    errors = ConfigValidator.validate(cfg, CONFIG_SCHEMA)
    assert any(key + ' must be one hex byte' in e for e in errors), errors
    with pytest.raises(ValueError, match=message(key)):
        bootstrap_settings('automatic_volume_defaults', cfg)


@pytest.mark.parametrize('key,nested', [('GATT.VOLUME_VALUE', {'Volume': {'Value': 'zz'}}),
                                        ('GATT.VOLUME_SEC_VALUE', {'Volume_Sec': {'Value': 'zz'}})])
def test_nested_json_spelling_is_validated_too(key, nested):
    with pytest.raises(ValueError, match=message(key)):
        bootstrap_settings('automatic_volume_defaults', config({'GATT': nested}))


@pytest.mark.parametrize('key,env', [('GATT.VOLUME_VALUE', 'ASHA_GATT_VOLUME_VALUE'),
                                     ('GATT.VOLUME_SEC_VALUE', 'ASHA_GATT_VOLUME_SEC_VALUE')])
def test_environment_value_is_validated(key, env):
    with patch.dict(os.environ, {env: '0xfg'}):
        with pytest.raises(ValueError, match=message(key)):
            bootstrap_settings('automatic_volume_defaults', config())
    with patch.dict(os.environ, {env: '0X7F'}):
        defaults = bootstrap_settings('automatic_volume_defaults', config())
        assert '0X7F' in (defaults.primary, defaults.secondary)


@pytest.mark.parametrize('key,flag', [('GATT.VOLUME_VALUE', '--gatt-volume-value'),
                                      ('GATT.VOLUME_SEC_VALUE', '--gatt-volume-sec-value')])
def test_cli_value_is_validated(key, flag):
    with pytest.raises(ValueError, match=message(key)):
        bootstrap_settings('automatic_volume_defaults', config({}, (flag, '1ff')))
    defaults = bootstrap_settings('automatic_volume_defaults', config({}, (flag, 'a0')))
    assert 'a0' in (defaults.primary, defaults.secondary)


@pytest.mark.parametrize('key', KEYS)
def test_json_number_is_not_stringified_into_a_byte(key):
    # {"VOLUME_VALUE": 10} stays an int; it is not taken as "10".
    cfg = config({'GATT': {section(key): 10}})
    assert any(e == rewrite_message(key + ' must be one hex byte 00..FF (two hex digits, optional 0x), e.g. 0xff')
               for e in ConfigValidator.validate(cfg, CONFIG_SCHEMA))
    with pytest.raises(ValueError, match=message(key)):
        bootstrap_settings('automatic_volume_defaults', cfg)


def test_valid_configured_values_are_kept_as_written():
    defaults = bootstrap_settings('automatic_volume_defaults',
                                  config({'GATT': {'VOLUME_VALUE': '0XE0', 'VOLUME_SEC_VALUE': '7f'}}))
    assert (defaults.primary, defaults.secondary) == ('0XE0', '7f')


# --- interaction with the environment override ------------------------------------

def test_override_still_replaces_both_valid_values():
    with patch.dict(os.environ, {'ASHA_GATT_VOLUME_OVERRIDE': '0x40'}):
        defaults = bootstrap_settings('automatic_volume_defaults', config({'GATT': {'VOLUME_VALUE': 'e0'}}))
    assert (defaults.primary, defaults.secondary, defaults.override) == ('40', '40', '40')


@pytest.mark.parametrize('key', KEYS)
def test_invalid_configured_value_rejected_even_when_overridden(key):
    with patch.dict(os.environ, {'ASHA_GATT_VOLUME_OVERRIDE': '0x40'}):
        with pytest.raises(ValueError, match=message(key)):
            bootstrap_settings('automatic_volume_defaults', config({'GATT': {section(key): 'bad'}}))


def test_override_rule_unchanged():
    with patch.dict(os.environ, {'ASHA_GATT_VOLUME_OVERRIDE': '0x400'}):
        with pytest.raises(ValueError, match='ENV.GATT_VOLUME_OVERRIDE_KEY selected value requires exactly one hexadecimal byte'):
            bootstrap_settings('automatic_volume_defaults', config())


# --- carried profiles, direct construction ------------------------------------------

@pytest.mark.parametrize('field,key', [('volume_value', 'GATT.VOLUME_VALUE'), ('volume_sec_value', 'GATT.VOLUME_SEC_VALUE')])
def test_gatt_policy_profile_rejects_invalid_carried_values(field, key):
    settings = bootstrap_settings('gatt_settings', config())
    assert isinstance(settings, GattManagerSettings)
    with pytest.raises(ValueError, match=message(key)):
        dataclasses.replace(settings, **{field: '0x1ff'})
    assert getattr(dataclasses.replace(settings, **{field: '0x10'}), field) == '0x10'


def test_reconnect_and_manager_profiles_share_the_rule():
    with pytest.raises(ValueError, match=message('GATT.VOLUME_SEC_VALUE')):
        ReconnectAttemptSettings(False, 0.0, '2a01', 'f')
    with pytest.raises(ValueError, match=message('GATT.VOLUME_VALUE')):
        BluetoothManagerCoreSettings(False, True, ('bluetoothctl',), 'fff', 'ff')
    with pytest.raises(ValueError, match=message('GATT.VOLUME_SEC_VALUE')):
        BluetoothManagerCoreSettings(False, True, ('bluetoothctl',), 'ff', None)


def test_carried_profiles_accept_what_the_owner_produced():
    with patch.dict(os.environ, {'ASHA_GATT_VOLUME_OVERRIDE': '0XAB'}):
        defaults = bootstrap_settings('automatic_volume_defaults', config())
    assert defaults.primary == 'ab'  # normalised override form stays inside the rule
    ReconnectAttemptSettings(False, 0.0, '2a01', defaults.secondary)
    BluetoothManagerCoreSettings(False, True, ('bluetoothctl',), defaults.primary, defaults.secondary)

