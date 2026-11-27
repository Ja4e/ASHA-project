"""ASHA.STARTUP_VOLUME_ENABLED / ASHA.STARTUP_VOLUME_VALUE: the configurable startup volume.

Source-verified facts these tests pin (asha_pipewire_sink, asha/Config.cxx): the sink parses
``--volume`` with ``std::stoi`` and *rejects* anything outside -128..0, so the hexadecimal byte the
user configures (signed 8-bit two's complement, the sink's own encoding) is passed as the decimal
integer it decodes to, never as a hex literal, and positive values are configuration errors rather
than clamped.
"""
import os
import re
from pathlib import Path
from unittest.mock import Mock, patch

import pytest

from asha_manager.cli import build_cli_parser
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.hierarchy import PINNED_CHANGE_CLASS
from asha_manager.config.loader import ConfigLoader, ConfigResolver
from asha_manager.config.settings import (
    AshaLaunchCommandSettings, resolve_sink_volume, startup_volume_from_hex)
from test_asha_launch_command_profile import FAST, _owner_with_holder, make, start
from test_configuration_rewiring import bootstrap_settings, config

PROCESS_DIR = Path(__file__).resolve().parents[1]


@pytest.fixture(autouse=True)
def clean_environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def volume_tokens(argv):
    return [argv[i:i + 2] for i, token in enumerate(argv) if token == '--volume']


def resolver(file_data=None, profile_data=None, argv=()):
    args = build_cli_parser().parse_args(list(argv))
    loader = ConfigLoader(vars(args), file_data=file_data or {}, profile_data=profile_data)
    return ConfigResolver(loader, DEFAULTS)


def effective(file_data=None, profile_data=None, argv=()):
    return AshaLaunchCommandSettings.from_config(resolver(file_data, profile_data, argv))


# ---------------------------------------------------------------- defaults and registration

def test_defaults_enabled_and_equal_to_the_previous_behaviour():
    assert DEFAULTS['ASHA']['STARTUP_VOLUME_ENABLED'] is True
    assert DEFAULTS['ASHA']['STARTUP_VOLUME_VALUE'] == '0xC0'
    # The previous launch argument was '--volume -64' (ASHA.SINK_VOLUME); the default hex byte decodes to it.
    assert startup_volume_from_hex(DEFAULTS['ASHA']['STARTUP_VOLUME_VALUE']) == DEFAULTS['ASHA']['SINK_VOLUME'] == -64


def test_default_configuration_launches_exactly_as_before():
    profile = effective()
    assert profile.startup_volume_enabled is True and profile.sink_volume == -64
    assert profile.command('/exe') == AshaLaunchCommandSettings().command('/exe')
    assert volume_tokens(profile.command('/exe')) == [['--volume', '-64']]
    assert profile.command('/exe')[:3] == [*profile.wrapper_cmd, '/exe', '--volume', '-64'][:3]


def test_registered_names_cli_env_and_restart_class():
    parser = build_cli_parser()
    assert parser.parse_args(['--no-asha-startup-volume-enabled']).asha_startup_volume_enabled is False
    assert parser.parse_args(['--asha-startup-volume-value', '0x9C']).asha_startup_volume_value == '0x9C'
    assert PINNED_CHANGE_CLASS['ASHA.STARTUP_VOLUME_ENABLED'] == PINNED_CHANGE_CLASS['ASHA.STARTUP_VOLUME_VALUE'] \
        == 'session_restart'
    assert AshaLaunchCommandSettings.CONFIG_KEYS['startup_volume_enabled'] == ('ASHA.STARTUP_VOLUME_ENABLED', bool)


# ---------------------------------------------------------------- hexadecimal to the sink's decimal

@pytest.mark.parametrize('text,decimal', [
    ('0xC0', -64), ('0xc0', -64), ('0XC0', -64), ('C0', -64), ('c0', -64), (' 0xC0 ', -64),
    ('0x80', -128),                                   # minimum valid value
    ('0x00', 0), ('0', 0), ('0x0', 0), ('00', 0),     # maximum valid value
    ('0xFF', -1), ('0x9C', -100), ('0xC4', -60), ('0xE0', -32), ('0xA0', -96), ('0x81', -127),
])
def test_hexadecimal_is_converted_to_the_decimal_the_sink_parses(text, decimal):
    assert startup_volume_from_hex(text) == decimal


@pytest.mark.parametrize('byte', range(256))
def test_every_byte_is_either_a_valid_sink_value_or_a_named_error(byte):
    text = f'0x{byte:02X}'
    if byte == 0 or byte >= 0x80:
        value = startup_volume_from_hex(text)
        assert -128 <= value <= 0 and (value & 0xFF) == byte      # the sink's own encoding, round trip
    else:
        with pytest.raises(ValueError, match='ASHA.STARTUP_VOLUME_VALUE'):
            startup_volume_from_hex(text)


def test_the_sink_never_receives_a_hexadecimal_token():
    for text in ('0xC0', '0x80', '0x00', '0xFF'):
        argv = AshaLaunchCommandSettings(sink_volume=startup_volume_from_hex(text)).command('/exe')
        token = volume_tokens(argv)[0][1]
        assert not token.lower().startswith('0x') and re.fullmatch(r'-?\d+', token)
        assert -128 <= int(token) <= 0


@pytest.mark.parametrize('bad', ['zz', '', ' ', '0x', '0xG0', '0x123', '123', '0x 40', '0x-40', '-0x40', '--', '0b1010',
                                 '0xC0 0xC0', '0xC0\n0', '٤٠', 'C0.0'])
def test_malformed_hexadecimal_is_rejected_with_the_setting_named(bad):
    with pytest.raises(ValueError, match='ASHA.STARTUP_VOLUME_VALUE'):
        startup_volume_from_hex(bad)


@pytest.mark.parametrize('bad', ['-0x40', '-0xC0', '-64', '-1', '-0x80'])
def test_negative_values_are_rejected(bad):
    with pytest.raises(ValueError, match='ASHA.STARTUP_VOLUME_VALUE'):
        startup_volume_from_hex(bad)


@pytest.mark.parametrize('bad', ['0x01', '0x40', '0x7F', '0x64', '7f'])
def test_values_outside_the_sinks_range_are_rejected_not_clamped(bad):
    with pytest.raises(ValueError, match=r'ASHA.STARTUP_VOLUME_VALUE .*decodes to \+\d+.*-128..0'):
        startup_volume_from_hex(bad)


@pytest.mark.parametrize('bad', [64, -64, 0, 192, 1.5, True, False, None, ['0xC0'], b'0xC0'])
def test_only_text_is_accepted(bad):
    with pytest.raises(ValueError, match='ASHA.STARTUP_VOLUME_VALUE requires a hexadecimal string'):
        startup_volume_from_hex(bad)


# ---------------------------------------------------------------- configuration sources and precedence

def test_custom_hex_value_from_the_user_file():
    profile = effective({'ASHA': {'STARTUP_VOLUME_VALUE': '0x9C'}})
    assert profile.sink_volume == -100 and volume_tokens(profile.command('/exe')) == [['--volume', '-100']]


def test_cli_and_environment_override_the_file():
    file_data = {'ASHA': {'STARTUP_VOLUME_VALUE': '0x9C'}}
    assert effective(file_data, argv=['--asha-startup-volume-value', '0xE0']).sink_volume == -32
    with patch.dict('os.environ', {'ASHA_ASHA_STARTUP_VOLUME_VALUE': '0x80'}):
        assert effective(file_data).sink_volume == -128            # ENV > file


def test_canonical_nested_spelling_is_accepted():
    profile = effective({'ASHA': {'VOLUME': {'SINK': {'STARTUP_VALUE': '0xA0', 'STARTUP_ENABLED': False}}}})
    assert profile.startup_volume_enabled is False and profile.sink_volume == -96


def test_hardware_profile_can_supply_the_startup_volume_and_the_user_file_beats_it():
    profile_data = {'ASHA': {'STARTUP_VOLUME_VALUE': '0x80'}}
    assert effective({}, profile_data).sink_volume == -128
    assert effective({'ASHA': {'STARTUP_VOLUME_VALUE': '0xE0'}}, profile_data).sink_volume == -32


def test_missing_and_null_configuration_use_the_defaults():
    assert effective({}).sink_volume == -64
    assert effective({'ASHA': {'STARTUP_VOLUME_VALUE': None}}).sink_volume == -64
    assert effective({'ASHA': {}}).startup_volume_enabled is True


def test_the_original_decimal_setting_keeps_working_when_the_hex_setting_is_not_set():
    assert effective({'ASHA': {'SINK_VOLUME': -30}}).sink_volume == -30
    assert effective({}, argv=['--asha-sink-volume', '-12']).sink_volume == -12


def test_the_hex_setting_wins_over_the_decimal_one_when_both_are_set():
    both = {'ASHA': {'SINK_VOLUME': -30, 'STARTUP_VOLUME_VALUE': '0xC0'}}
    assert effective(both).sink_volume == -64
    assert effective({'ASHA': {'SINK_VOLUME': -30}}, argv=['--asha-startup-volume-value', '0x80']).sink_volume == -128


@pytest.mark.parametrize('values,message', [
    ({'STARTUP_VOLUME_VALUE': 'zz'}, 'ASHA.STARTUP_VOLUME_VALUE'),
    ({'STARTUP_VOLUME_VALUE': '0x40'}, 'ASHA.STARTUP_VOLUME_VALUE'),
    ({'STARTUP_VOLUME_VALUE': 64}, 'ASHA.STARTUP_VOLUME_VALUE'),
    ({'STARTUP_VOLUME_ENABLED': 'maybe'}, 'ASHA.STARTUP_VOLUME_ENABLED'),      # not a boolean spelling
    ({'STARTUP_VOLUME_ENABLED': [True]}, 'ASHA.STARTUP_VOLUME_ENABLED'),
])
def test_invalid_configuration_is_a_clear_error_naming_the_setting(values, message):
    with pytest.raises(ValueError, match=message):
        effective({'ASHA': values})


def test_an_invalid_value_is_an_error_even_while_the_feature_is_disabled():
    with pytest.raises(ValueError, match='ASHA.STARTUP_VOLUME_VALUE'):
        effective({'ASHA': {'STARTUP_VOLUME_ENABLED': False, 'STARTUP_VOLUME_VALUE': '0x40'}})


def test_a_minimal_config_carrier_without_get_raw_falls_back_to_the_decimal_setting():
    class Carrier:
        def get(self, key, hint=str, default=None, **_):
            return {'ASHA.SINK_VOLUME': -20}.get(key, default)
    assert resolve_sink_volume(Carrier()) == -20


# ---------------------------------------------------------------- argv generation

def test_disabled_adds_no_volume_argument_and_leaves_everything_else():
    on = AshaLaunchCommandSettings(args=['--a'], extra_args=['--b'], wrapper_cmd=['nice']).command('/exe')
    off = AshaLaunchCommandSettings(args=['--a'], extra_args=['--b'], wrapper_cmd=['nice'],
                                    startup_volume_enabled=False).command('/exe')
    assert volume_tokens(off) == [] and off == [token for token in on if token not in ('--volume', '-64')]
    assert off == ['nice', '/exe', '--a', '--b']


def test_disabled_does_not_suppress_an_explicit_volume_in_args_or_a_requested_volume():
    off = AshaLaunchCommandSettings(startup_volume_enabled=False, args=['--volume', '-30'])
    assert volume_tokens(off.command('/exe')) == [['--volume', '-30']]            # user-supplied token
    assert volume_tokens(off.command('/exe', volume=-90)) == [['--volume', '-90'], ['--volume', '-30']]   # override first


def test_enabled_keeps_the_token_order_before_args_so_an_explicit_token_still_wins():
    argv = AshaLaunchCommandSettings(args=['--volume', '-30']).command('/exe')
    assert volume_tokens(argv) == [['--volume', '-64'], ['--volume', '-30']]


# ---------------------------------------------------------------- the real launch path (fake Popen)

@pytest.mark.parametrize('use_pty', [True, False])
def test_default_launch_passes_volume_minus_64(use_pty):
    _cfg, _settings, owner = make({'USE_PTY': use_pty})
    _result, _proc, popen, _openpty, _close = start(owner)
    argv = popen.call_args.args[0]
    assert volume_tokens(argv) == [['--volume', '-64']]
    assert argv[argv.index('/fake/asha') + 1:argv.index('/fake/asha') + 3] == ['--volume', '-64']


@pytest.mark.parametrize('use_pty', [True, False])
def test_launch_applies_the_configured_hex_volume_as_decimal(use_pty):
    _cfg, _settings, owner = make({'USE_PTY': use_pty, 'STARTUP_VOLUME_VALUE': '0x9C', 'WRAPPER_CMD': []})
    _result, _proc, popen, _openpty, _close = start(owner)
    assert popen.call_args.args[0][:3] == ['/fake/asha', '--volume', '-100']


@pytest.mark.parametrize('use_pty', [True, False])
def test_launch_with_the_feature_disabled_injects_nothing(use_pty):
    _cfg, _settings, owner = make({'USE_PTY': use_pty, 'STARTUP_VOLUME_ENABLED': False, 'WRAPPER_CMD': []})
    _result, _proc, popen, _openpty, _close = start(owner)
    assert volume_tokens(popen.call_args.args[0]) == []
    assert popen.call_args.args[0][0] == '/fake/asha'


def test_cli_override_reaches_the_launch():
    _cfg, _settings, owner = make({'WRAPPER_CMD': []}, argv=['--asha-startup-volume-value', '0xE0'])
    assert start(owner)[2].call_args.args[0][:3] == ['/fake/asha', '--volume', '-32']


def test_every_relaunch_and_sink_restart_carries_the_startup_volume():
    """A restart is terminate() followed by start(); start() is the only place the sink is created."""
    _cfg, _settings, owner = make({'STARTUP_VOLUME_VALUE': '0xA0', 'WRAPPER_CMD': []})
    for _ in range(3):
        owner.terminate()
        argv = start(owner)[2].call_args.args[0]
        assert argv[:3] == ['/fake/asha', '--volume', '-96']


def test_a_gui_requested_volume_still_feeds_later_launches_exactly_as_before():
    from asha_manager.core.requested_volume import RequestedVolumeState
    _cfg, settings, _owner = make({'STARTUP_VOLUME_VALUE': '0xA0', 'WRAPPER_CMD': []})
    holder = RequestedVolumeState()
    owner = _owner_with_holder(settings, holder)
    assert start(owner)[2].call_args.args[0][:3] == ['/fake/asha', '--volume', '-96']      # first launch: startup volume
    holder.record('0xE0')
    assert start(owner)[2].call_args.args[0][:3] == ['/fake/asha', '--volume', '-32']       # then the request


def test_disabled_feature_with_a_gui_request_keeps_the_runtime_volume_behaviour():
    from asha_manager.core.requested_volume import RequestedVolumeState
    _cfg, settings, _owner = make({'STARTUP_VOLUME_ENABLED': False, 'WRAPPER_CMD': []})
    holder = RequestedVolumeState()
    owner = _owner_with_holder(settings, holder)
    assert volume_tokens(start(owner)[2].call_args.args[0]) == []
    holder.record('0xE0')
    assert start(owner)[2].call_args.args[0][:3] == ['/fake/asha', '--volume', '-32']


def test_the_startup_volume_is_a_process_creation_argument_not_a_post_start_adjustment():
    _cfg, _settings, owner = make({'STARTUP_VOLUME_VALUE': '0xA0', 'WRAPPER_CMD': []})
    _result, proc, popen, _openpty, _close = start(owner)
    assert popen.call_count == 1 and popen.call_args.args[0][1:3] == ['--volume', '-96']
    assert not [call for call in proc.method_calls if call[0].startswith('stdin')]   # nothing written to the sink afterwards


# ---------------------------------------------------------------- scope guards

def test_unrelated_volume_settings_are_unaffected_by_the_startup_volume():
    cfg = config({'ASHA': {**FAST, 'STARTUP_VOLUME_VALUE': '0x80', 'STARTUP_VOLUME_ENABLED': False}}, [])
    assert cfg.get('GATT.VOLUME_VALUE', str, None) == DEFAULTS['GATT']['VOLUME_VALUE']
    assert cfg.get('GATT.VOLUME_SEC_VALUE', str, None) == DEFAULTS['GATT']['VOLUME_SEC_VALUE']
    assert cfg.get('ASHA_CONTROL.VOLUME', str, None) == DEFAULTS['ASHA_CONTROL']['VOLUME']
    assert cfg.get('ASHA.SINK_VOLUME', int, None) == DEFAULTS['ASHA']['SINK_VOLUME']


def test_the_process_carrier_reflects_both_settings_from_the_real_bootstrap():
    cfg = config({'ASHA': {**FAST, 'STARTUP_VOLUME_VALUE': '0xA0', 'STARTUP_VOLUME_ENABLED': False}}, [])
    settings = bootstrap_settings('process_settings', cfg)
    assert settings.sink_volume == -96 and settings.startup_volume_enabled is False
    captured = AshaLaunchCommandSettings.capture(settings)
    assert captured.command('/exe') == AshaLaunchCommandSettings(startup_volume_enabled=False).command('/exe')


def test_only_the_launch_profile_builds_the_sink_volume_argument():
    """Guard: no other module may hard-code a '--volume' argument for the sink."""
    offenders = []
    for path in PROCESS_DIR.rglob('*.py'):
        if 'tests' in path.parts:
            continue
        text = path.read_text(encoding='utf-8')
        if re.search(r"""['"]--volume['"]""", text):
            offenders.append(str(path.relative_to(PROCESS_DIR)))
    # defaults.py only documents the argument in the setting annotations; the single builder is the launch profile.
    assert sorted(offenders) == [str(Path('config/defaults.py')), str(Path('config/settings/asha.py'))]
    process = (PROCESS_DIR / 'process/asha.py').read_text(encoding='utf-8')
    assert process.count('Popen(') == 2 and process.count('launch.command(') == 2   # pty and plain variants of one launch
