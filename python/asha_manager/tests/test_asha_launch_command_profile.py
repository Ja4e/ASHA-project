"""Actual AshaProcessManager.start launch path with fake Popen/PTY; no real spawn."""
from contextlib import ExitStack
from dataclasses import FrozenInstanceError
from unittest.mock import Mock, patch
import pytest
from asha_manager.process import asha
from asha_manager.config.settings import AshaLaunchCommandSettings
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.session_config import SessionConfig
from test_configuration_rewiring import config, bootstrap_settings, force_fields

# Skip startup observation waits: empty marker and zero fallback delay.
FAST = {'STARTUP_READY_MARKER': '', 'STARTUP_DELAY': 0}


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def make(values=None, argv=(), **direct):
    cfg = config({'ASHA': {**FAST, **(values or {})}}, list(argv))
    settings = bootstrap_settings('process_settings', cfg)
    for name, value in direct.items():
        force_fields(settings, **{name: value})
    owner = asha.AshaProcessManager(settings, Mock())
    owner.is_running = Mock(return_value=False)
    owner._auto_build = Mock(return_value=True)
    owner._get_target_path = Mock(return_value='/fake/asha')
    owner.terminate = Mock()
    return cfg, settings, owner


def start(owner, popen_error=None):
    proc = Mock(pid=42)
    proc.stdout.fileno.return_value = 17
    proc.poll.return_value = None
    with ExitStack() as stack:
        popen = stack.enter_context(patch.object(
            asha.subprocess, 'Popen', side_effect=popen_error, return_value=proc))
        openpty = stack.enter_context(patch.object(asha.pty, 'openpty', return_value=(30, 31)))
        close = stack.enter_context(patch.object(asha.os, 'close'))
        stack.enter_context(patch.object(asha.fcntl, 'fcntl', return_value=0))
        stack.enter_context(patch.object(asha.time, 'sleep'))
        stack.enter_context(patch.object(ConfigResolver, 'get', side_effect=AssertionError('late read')))
        result = owner.start()
    return result, proc, popen, openpty, close


@pytest.mark.parametrize('use_pty', [True, False])
@pytest.mark.parametrize('close_fds', [True, False])
def test_nondefault_argv_and_stdio_are_cached_and_isolated(use_pty, close_fds):
    cfg, settings, owner = make({'ARGS': ['--a', '1'], 'EXTRA_ARGS': ['--b', ''],
                                 'WRAPPER_CMD': ['nice', '-n', '5'],
                                 'USE_PTY': use_pty, 'CLOSE_FDS': close_fds})
    # The carrier is frozen with tuple argv, so in-place list
    # mutation is impossible; forced field writes still cannot reach the profile.
    assert isinstance(settings.args, tuple)
    with pytest.raises(AttributeError):
        settings.args.append('mutated')
    force_fields(settings, args=['mutated']); force_fields(settings, extra_args=['x']); force_fields(settings, wrapper_cmd=['y'])
    force_fields(settings, use_pty=not use_pty); force_fields(settings, close_fds=not close_fds)
    cfg._loader._file_data['ASHA'].clear()
    result, proc, popen, openpty, close = start(owner)
    popen.assert_called_once()
    assert popen.call_args.args[0] == ['nice', '-n', '5', '/fake/asha', '--volume', '-64',
                                       '--a', '1', '--b', '']
    kwargs = popen.call_args.kwargs
    assert kwargs['close_fds'] is close_fds
    assert kwargs['start_new_session'] is True  # USE_PROCESS_GROUP default unchanged
    if use_pty:
        openpty.assert_called_once_with()
        assert (kwargs['stdin'], kwargs['stdout'], kwargs['stderr']) == (31, 31, 31)
        close.assert_any_call(31)  # parent's slave copy always closed
        assert result == (42, proc, 30, True)
    else:
        openpty.assert_not_called()
        assert 'stdin' not in kwargs
        assert (kwargs['stdout'], kwargs['stderr']) == (asha.subprocess.PIPE, asha.subprocess.STDOUT)
        assert result == (42, proc, 17, False)
    owner.terminate.assert_not_called()


def test_registered_default_command_is_unchanged():
    assert AshaLaunchCommandSettings() == AshaLaunchCommandSettings.from_config(config())
    _, _, owner = make()
    _, _, popen, _, _ = start(owner)
    # The registered default now carries the ASHA.SINK_VOLUME tokens
    # (default -64 == the sink's own CLI default, see test_asha_sink_volume.py).
    assert popen.call_args.args[0] == ['stdbuf', '-oL', '/fake/asha', '--volume', '-64',
                                       '--buffer_algorithm', 'threaded', '--phy2m',
                                       '--timeout', '200']
    assert popen.call_args.kwargs['close_fds'] is DEFAULTS['ASHA']['CLOSE_FDS'] is True


@pytest.mark.parametrize('wrapper,expected', [
    (None, []), ('', []), ('one token', ['one token']), ([], []), (('x',), ['x']),
    (['a', '', None, 'b'], ['a', 'b'])])
def test_historical_direct_wrapper_normalization(wrapper, expected):
    _, _, owner = make(wrapper_cmd=wrapper)
    _, _, popen, _, _ = start(owner)
    assert popen.call_args.args[0][:len(expected) + 1] == expected + ['/fake/asha']


def test_each_launch_receives_a_fresh_argv_list():
    _, _, owner = make()
    _, _, first, _, _ = start(owner)
    first.call_args.args[0].append('mutated-by-callee')
    _, _, second, _, _ = start(owner)
    assert second.call_args.args[0][-1] == '200'


# --- Field direction 2026-10-16: the last GUI-requested volume byte feeds
# --- the sink on every launch AFTER the request (the "second session").

def _owner_with_holder(settings, holder):
    from asha_manager.core.requested_volume import RequestedVolumeState
    assert isinstance(holder, RequestedVolumeState)
    owner = asha.AshaProcessManager(settings, Mock(), requested_volume=holder)
    owner.is_running = Mock(return_value=False)
    owner._auto_build = Mock(return_value=True)
    owner._get_target_path = Mock(return_value='/fake/asha')
    owner.terminate = Mock()
    return owner


def _argv_volume(argv):
    index = argv.index('--volume')
    return argv[index + 1]


def test_command_profile_override_keyword_only_and_default_identical():
    profile = AshaLaunchCommandSettings()
    assert profile.command('/exe') == profile.command('/exe', volume=None) == \
        profile.command('/exe', volume=profile.sink_volume)
    assert profile.command('/exe', volume=-1)[3:5] == ['--volume', '-1']
    assert profile.command('/exe', volume=-128)[3:5] == ['--volume', '-128']
    # The frozen profile itself is never mutated by the override.
    assert profile.sink_volume == DEFAULTS['ASHA']['SINK_VOLUME']
    with pytest.raises(TypeError):
        profile.command('/exe', -1)  # keyword-only, no positional drift


def test_launch_after_gui_request_feeds_converted_byte():
    from asha_manager.core.requested_volume import RequestedVolumeState
    _, settings, _ = make()
    holder = RequestedVolumeState()
    owner = _owner_with_holder(settings, holder)
    holder.record('0xC0')
    _, _, popen, _, _ = start(owner)
    # 0xC0 -> hex_to_volume -> -64 (the field's worked example).
    assert _argv_volume(popen.call_args.args[0]) == '-64'
    owner.logger.info.assert_any_call(
        "Sink launch --volume %s (last GUI-requested byte %s)", -64, '0xC0')


def test_launch_without_request_keeps_configured_volume():
    from asha_manager.core.requested_volume import RequestedVolumeState
    _, settings, _ = make()
    owner = _owner_with_holder(settings, RequestedVolumeState())  # empty holder
    _, _, popen, _, _ = start(owner)
    assert _argv_volume(popen.call_args.args[0]) == '-64'
    owner.logger.info.assert_not_called()


def test_first_launch_keeps_configured_then_second_session_carries_request():
    """The exact 'second session' sequence: launch (no request yet) keeps
    ASHA.SINK_VOLUME; the GTK request lands while that sink runs (the
    running sink is never adjusted); the NEXT launch carries the byte."""
    from asha_manager.core.requested_volume import RequestedVolumeState
    _, settings, _ = make()
    holder = RequestedVolumeState()
    owner = _owner_with_holder(settings, holder)
    _, _, popen, _, _ = start(owner)
    assert _argv_volume(popen.call_args.args[0]) == '-64'  # first session
    holder.record('0xFF')  # user requests through the GTK UI mid-session
    _, _, popen, _, _ = start(owner)  # second session launch
    assert _argv_volume(popen.call_args.args[0]) == '-1'
    owner.logger.info.assert_any_call(
        "Sink launch --volume %s (last GUI-requested byte %s)", -1, '0xFF')
    # A later request replaces the byte for the launch after it.
    holder.record('0x80')
    _, _, popen, _, _ = start(owner)
    assert _argv_volume(popen.call_args.args[0]) == '-128'


def test_launch_without_holder_keeps_configured_volume():
    _, _, owner = make()  # minimal wiring: no holder at all
    _, _, popen, _, _ = start(owner)
    assert _argv_volume(popen.call_args.args[0]) == '-64'


@pytest.mark.parametrize('use_pty', [True, False])
def test_missing_wrapper_or_pty_failure_is_startup_failure_without_fallback(use_pty):
    _, _, owner = make({'USE_PTY': use_pty})
    result, _, popen, openpty, close = start(owner, FileNotFoundError(2, 'missing', 'stdbuf'))
    assert result is None
    popen.assert_called_once()  # no unwrapped retry and no PTY-to-pipe switch
    assert popen.call_args.args[0][0] == 'stdbuf'
    if use_pty:
        assert {c.args[0] for c in close.call_args_list} == {30, 31}
    else:
        openpty.assert_not_called()
    owner.terminate.assert_not_called()


@pytest.mark.parametrize('field,bad', [
    ('args', 'abc'), ('args', [5]), ('args', ['a\0']), ('extra_args', None), ('extra_args', [b'x']),
    ('wrapper_cmd', 5), ('wrapper_cmd', ['a', 5]), ('wrapper_cmd', ['a', False]),
    ('wrapper_cmd', ['x\0']), ('wrapper_cmd', 'x\0'),
    ('wrapper_cmd', AshaLaunchCommandSettings.COERCION_FAILED),
    ('use_pty', 1), ('use_pty', None), ('close_fds', 'yes'), ('close_fds', 0)])
def test_invalid_direct_values_rejected_before_resources(field, bad):
    settings = bootstrap_settings('process_settings', config())
    force_fields(settings, **{field: bad})
    with patch.object(asha.threading, 'Lock') as lock:
        with pytest.raises(ValueError):
            asha.AshaProcessManager(settings, Mock())
    lock.assert_not_called()


@pytest.mark.parametrize('key,bad', [
    ('ARGS', '[bad'), ('EXTRA_ARGS', [1]), ('WRAPPER_CMD', '[bad'), ('WRAPPER_CMD', ['a', 5]),
    ('USE_PTY', 'maybe'), ('CLOSE_FDS', 'maybe')])
def test_invalid_source_values_fail_preflight_and_bootstrap(key, bad):
    cfg = config({'ASHA': {key: bad}})
    assert any('ASHA.' + key in e for e in ConfigValidator.validate(cfg, CONFIG_SCHEMA))
    with pytest.raises(ValueError):
        AshaLaunchCommandSettings.capture(bootstrap_settings('process_settings', cfg))


@pytest.mark.parametrize('raw,expected', [
    ('stdbuf,-oL', ('stdbuf', '-oL')), ('["nice","-n","5"]', ('nice', '-n', '5')),
    ('stdbuf -oL', ('stdbuf -oL',)), ('[]', ())])
def test_environment_text_uses_existing_list_coercion_without_shell_splitting(raw, expected):
    with patch.dict('os.environ', {'ASHA_ASHA_WRAPPER_CMD': raw}):
        assert AshaLaunchCommandSettings.from_config(config()).wrapper_cmd == expected


@pytest.mark.parametrize('argv,expected', [
    (['--wrapper-cmd'], ()), (['--wrapper-cmd=nice'], ('nice',)),
    (['--asha-wrapper-cmd=stdbuf,-oL'], ('stdbuf', '-oL'))])
def test_legacy_and_catalog_wrapper_flags(argv, expected):
    cfg = config(argv=argv)
    assert AshaLaunchCommandSettings.from_config(cfg).wrapper_cmd == expected
    assert AshaLaunchCommandSettings.capture(bootstrap_settings('process_settings', cfg)).wrapper_cmd == expected


LIST_TIERS = (['json'], 'cli', 'env', ['overlay'])


@pytest.mark.parametrize('name', list(AshaLaunchCommandSettings.CONFIG_KEYS))
def test_precedence_overlay_immutable_and_classification(name):
    key, hint = AshaLaunchCommandSettings.CONFIG_KEYS[name]
    flag = '--' + key.lower().replace('.', '-').replace('_', '-')
    if hint is bool:
        json_value, argv, env_value, overlay_value = True, ['--no-' + flag[2:]], 'true', True
        expected_env, expected_cli = True, False
    elif hint is int:
        # ASHA.SINK_VOLUME: one signed integer in -128..0; JSON/ENV/CLI/overlay
        # sources resolve to the same integer, and out-of-range sources are
        # rejected by the profile (covered in test_asha_sink_volume.py).
        json_value, argv, env_value, overlay_value = -100, [flag + '=-100'], '-100', -10
        expected_env, expected_cli = -100, -100
    else:
        json_value, argv, env_value, overlay_value = ['json'], [flag + '=cli'], 'env', ['overlay']
        expected_env, expected_cli = ('env',), ('cli',)
    cfg = config({'ASHA': {key.split('.')[1]: json_value}}, argv)
    with patch.dict('os.environ', {'ASHA_' + key.replace('.', '_'): env_value}):
        old = AshaLaunchCommandSettings.from_config(cfg)
    assert getattr(old, name) == expected_env
    assert getattr(AshaLaunchCommandSettings.from_config(cfg), name) == expected_cli
    overlay = SessionConfig(cfg)
    overlay.set(key, overlay_value)
    if hint is list:
        expected_overlay = tuple(overlay_value)
    else:
        expected_overlay = overlay_value
    assert getattr(AshaLaunchCommandSettings.from_config(overlay), name) == expected_overlay
    assert getattr(old, name) == expected_env
    with pytest.raises(FrozenInstanceError):
        setattr(old, name, overlay_value)
    assert ConfigChangeHandler(Mock(), Mock(), Mock()).classify(key) == 'session_restart'

