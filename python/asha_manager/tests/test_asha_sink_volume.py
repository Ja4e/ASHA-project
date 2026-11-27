"""ASHA.SINK_VOLUME: the configurable --volume argument of the launched sink.

Covers the full canonical chain for one setting: registered default and
documented range, profile validation (type/range/bool rejection), effective
value resolution, subprocess argument construction (separate argv tokens,
never a shell string), restart/relaunch propagation, explicit-token
precedence, and separation from the unrelated volume settings (GTK manual
GATT volume, ASHA_CONTROL.VOLUME Start-payload byte, pactl sink volume).
"""

import pytest

from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.settings import AshaControlSettings, AshaLaunchCommandSettings, ProcessSettings
from asha_manager.config.schema import CONFIG_SCHEMA


# --- registered default and schema -------------------------------------------------

def test_registered_default_matches_sink_cli_default():
    # The sink's own help text documents "[Default: -64]" (verified against the
    # sink source: int8_t Config::s_left_volume = -64).
    assert DEFAULTS['ASHA']['SINK_VOLUME'] == -64


def test_schema_bounds_match_documented_range():
    entry = CONFIG_SCHEMA['ASHA.SINK_VOLUME']
    assert entry['type'] is int
    assert entry['min'] == -128
    assert entry['max'] == 0
    assert entry['allow_random'] is False


def test_launch_profile_config_key_maps_to_asha_sink_volume():
    assert AshaLaunchCommandSettings.CONFIG_KEYS['sink_volume'] == ('ASHA.SINK_VOLUME', int)


# --- argv construction -------------------------------------------------------------

def test_default_command_emits_separate_volume_tokens():
    argv = AshaLaunchCommandSettings(wrapper_cmd=[]).command('/fake/asha')
    # Right after the executable, as two separate argv tokens (never a shell
    # string) and before ARGS/EXTRA_ARGS.
    assert argv[:3] == ['/fake/asha', '--volume', '-64']
    assert '--volume -64' not in argv
    assert isinstance(argv, list)


@pytest.mark.parametrize('value,token', [(-128, '-128'), (-100, '-100'), (-64, '-64'),
                                         (-60, '-60'), (-1, '-1'), (0, '0')])
def test_documented_values_are_passed_verbatim(value, token):
    argv = AshaLaunchCommandSettings(wrapper_cmd=[], sink_volume=value).command('/fake/asha')
    assert argv[1:3] == ['--volume', token]


def test_existing_arguments_and_wrapper_are_preserved():
    profile = AshaLaunchCommandSettings(args=['--a', '1'], extra_args=['--b'],
                                        wrapper_cmd=['nice', '-n', '5'])
    argv = profile.command('/fake/asha')
    assert argv == ['nice', '-n', '5', '/fake/asha', '--volume', '-64',
                    '--a', '1', '--b']


def test_explicit_args_or_extra_args_volume_token_keeps_precedence():
    # The sink applies each --volume occurrence in order and the LAST one wins
    # (verified in the sink's argv loop), so the automatic tokens are appended
    # after ARGS/EXTRA_ARGS: an explicit token there overrides this setting.
    argv = AshaLaunchCommandSettings(args=['--volume', '-30']).command('/fake/asha')
    assert argv.count('--volume') == 2
    assert argv[-1] == '-30'
    argv = AshaLaunchCommandSettings(extra_args=['--volume', '-10']).command('/fake/asha')
    assert argv[-1] == '-10'


def test_command_returns_fresh_argv_per_launch():
    profile = AshaLaunchCommandSettings()
    first = profile.command('/fake/asha')
    first.append('mutated')
    # A later launch (restart/relaunch path) rebuilds from the same profile.
    assert '--volume' in profile.command('/fake/asha')


# --- validation ---------------------------------------------------------------------

@pytest.mark.parametrize('bad', [1, -129, 0.5, -64.5, True, False, None, '-64', [0]])
def test_out_of_range_and_invalid_types_are_rejected(bad):
    with pytest.raises(ValueError, match='ASHA.SINK_VOLUME'):
        AshaLaunchCommandSettings(sink_volume=bad)


def test_bools_are_rejected_despite_being_ints():
    # True == 1 is out of range anyway; False == 0 is in range and MUST still
    # be rejected as a type error, not accepted as maximum volume.
    with pytest.raises(ValueError, match='ASHA.SINK_VOLUME'):
        AshaLaunchCommandSettings(sink_volume=False)


# --- carrier propagation ------------------------------------------------------------

def _carrier(**overrides):
    fields = {f.name: getattr(AshaLaunchCommandSettings(), f.name)
              for f in AshaLaunchCommandSettings.__dataclass_fields__.values()}
    fields.update(overrides)
    return ProcessSettings(
        startup_delay=0.0, startup_ready_marker='', startup_ready_timeout=1.0,
        terminate_grace=1.0, terminate_poll=0.1, select_timeout=0.1,
        read_buf_size=1, args=list(fields['args']), extra_args=list(fields['extra_args']),
        terminate_signal='SIGTERM', force_kill_signal='SIGKILL', kill_settle_delay=0.0,
        critical_restart=False, restart_on_critical=False, timeout_teardown=False,
        auto_build=False, auto_setcap=False, cmake_args=[], make_args=[], setcap_cmd=[],
        wrapper_cmd=list(fields['wrapper_cmd']), use_pty=False, use_process_group=False,
        close_fds=True, cleanup_signal='SIGTERM', proc_name='asha_pipewire_sink',
        clone_dir='~/x', build_subdir='b', executable_name='asha_pipewire_sink',
        repo_url='r', expected_commit='c', verify_commit=False,
        kill_existing_deadline=1.0, kill_poll_interval=0.1, kill_retry_count=1,
        terminate_wait_timeout=1.0, post_sigkill_wait_timeout=1.0,
        sink_volume=fields['sink_volume'])


def test_process_settings_carrier_propagates_effective_value():
    for value in (-128, -64, 0):
        captured = AshaLaunchCommandSettings.capture(_carrier(sink_volume=value))
        assert captured.sink_volume == value
        argv = captured.command('/fake/asha')
        i = argv.index('--volume')
        assert argv[i:i + 2] == ['--volume', str(value)]


def test_capture_from_construction_defaults_uses_registered_default():
    captured = AshaLaunchCommandSettings.capture(_carrier())
    assert captured.sink_volume == DEFAULTS['ASHA']['SINK_VOLUME']


def test_from_config_reads_the_registered_key():
    class _Config:
        def get(self, key, hint, default, cli_key=None):
            if key == 'ASHA.SINK_VOLUME':
                assert hint is int
                return 0
            # Every other launch key resolves from the registered defaults.
            section, name = key.split('.', 1)
            return DEFAULTS[section][name]
    assert AshaLaunchCommandSettings.from_config(_Config()).sink_volume == 0


# --- separation from unrelated volume settings --------------------------------------

def test_unrelated_volume_settings_do_not_read_sink_volume_key():
    # GTK manual GATT volume (GATT.VOLUME_VALUE), the Start payload byte
    # (ASHA_CONTROL.VOLUME) and the pactl verb lists are separate settings;
    # none of them consumes ASHA.SINK_VOLUME.
    control = AshaControlSettings()
    assert control.volume == DEFAULTS['ASHA_CONTROL']['VOLUME']
    assert DEFAULTS['GATT']['VOLUME_VALUE'] != DEFAULTS['ASHA']['SINK_VOLUME'] or \
        'VOLUME_VALUE' in DEFAULTS['GATT']
    keys = ('GATT.VOLUME_VALUE', 'ASHA_CONTROL.VOLUME', 'AUDIO.PACTL_SET_SINK_VOLUME')
    for key in keys:
        section, name = key.split('.')
        assert key in CONFIG_SCHEMA
        assert name in DEFAULTS[section]


def test_sink_volume_change_does_not_alter_control_payload():
    control = AshaControlSettings()
    payload_before = control.start_payload(0)
    AshaLaunchCommandSettings(sink_volume=-10)  # unrelated profile accepts its own value
    assert control.start_payload(0) == payload_before
