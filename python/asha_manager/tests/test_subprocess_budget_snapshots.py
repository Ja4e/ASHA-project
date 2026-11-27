"""Configured build/cleanup budgets reach actual mocked subprocess consumers.

No real build, executable, audio operation, lock, filesystem mutation or signal.
"""
from contextlib import ExitStack
from dataclasses import FrozenInstanceError
from types import SimpleNamespace as NS
from unittest.mock import MagicMock, Mock, patch
import atexit
import fcntl
import os
import subprocess
import time

import pytest

from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.process import asha
from asha_manager.core import lock
from test_cached_config_consumers import config
from test_configuration_rewiring import bootstrap_settings, force_fields
from _module_view import ModuleView

KEYS = ('ASHA_BUILD.CLONE_TIMEOUT', 'ASHA_BUILD.REVISION_TIMEOUT',
        'ASHA_BUILD.CONFIGURE_TIMEOUT', 'ASHA_BUILD.BUILD_TIMEOUT',
        'LOCK.CLEANUP_COMMAND_TIMEOUT', 'ASHA_BUILD.LOCK_TIMEOUT', 'ASHA_BUILD.LOCK_POLL_INTERVAL')


def build_settings():
    cfg = config({'ASHA': {'AUTO_BUILD': True, 'AUTO_SETCAP': False,
                           'CMAKE_ARGS': ['--configure-option'], 'MAKE_ARGS': ['--build-option']},
                  'APP': {'EXPECTED_COMMIT': 'known-good', 'VERIFY_COMMIT': True,
                          'CLONE_DIR': '/fake/source', 'REPO_URL': 'https://invalid.test/repo'},
                  'ASHA_BUILD': {'GIT_CMD': ['clone-tool'], 'GIT_REV_PARSE_CMD': ['revision-tool'],
                                 'CMAKE_CMD': ['configure-tool'], 'MAKE_CMD': ['build-tool'],
                                 'CLONE_TIMEOUT': 1.25, 'REVISION_TIMEOUT': 2.25,
                                 'CONFIGURE_TIMEOUT': 3.25, 'BUILD_TIMEOUT': 4.25}})
    return cfg, bootstrap_settings('process_settings', cfg)


@pytest.fixture
def build_io():
    # Scoped to asha.py (see _module_view): other modules and threads keep the
    # real subprocess/os/fcntl, so no foreign call can reach these doubles.
    run = MagicMock(return_value=NS(stdout='known-good\n', returncode=0))
    mkdir, opened, close, flock = MagicMock(), MagicMock(return_value=42), MagicMock(), MagicMock()
    path = ModuleView(os.path, isfile=MagicMock(return_value=False), isdir=MagicMock(return_value=False))
    with ExitStack() as stack:
        stack.enter_context(patch.object(asha, 'subprocess', ModuleView(subprocess, run=run)))
        stack.enter_context(patch.object(asha, 'os', ModuleView(os, path=path, makedirs=mkdir, open=opened, close=close)))
        stack.enter_context(patch.object(asha, 'fcntl', ModuleView(fcntl, flock=flock)))
        yield run, opened, close, flock, mkdir


def test_build_profile_routes_all_commands_and_budgets_and_copies_lists(build_io):
    run, opened, close, flock, mkdir = build_io
    cfg, settings = build_settings()
    manager = asha.AshaProcessManager(settings, Mock())
    profile = manager._build_commands
    for name in ('git_cmd', 'git_rev_parse_cmd', 'cmake_cmd', 'make_cmd', 'cmake_args', 'make_args'):
        # Frozen tuple carrier: replace instead of append.
        force_fields(settings, **{name: tuple(getattr(settings, name)) + ('MUTATED',)})
    for name in ('clone_timeout', 'revision_timeout', 'configure_timeout', 'build_timeout'):
        force_fields(settings, **{name: 999.})
    for key in KEYS[:-1]:
        cfg.set(key, 888.)
    assert manager._auto_build() is True
    calls = run.call_args_list
    assert [c.args[0][0] for c in calls] == ['clone-tool', 'revision-tool', 'configure-tool', 'build-tool']
    assert [c.kwargs['timeout'] for c in calls] == [1.25, 2.25, 3.25, 4.25]
    assert calls[2].args[0] == ['configure-tool', '--configure-option']
    assert calls[3].args[0] == ['build-tool', '--build-option']
    assert all('MUTATED' not in c.args[0] for c in calls)
    assert manager._build_commands is profile
    with pytest.raises(FrozenInstanceError):
        profile.build_timeout = 123.
    close.assert_called_once_with(42)
    assert flock.call_args_list[-1].args == (42, asha.fcntl.LOCK_UN)


@pytest.mark.parametrize('failure_stage', range(4))
def test_build_timeout_aborts_without_retry_or_later_commands(build_io, failure_stage):
    run, opened, close, flock, mkdir = build_io
    cfg, settings = build_settings()
    force_fields(settings, auto_setcap=True)
    manager = asha.AshaProcessManager(settings, Mock())
    def invoke(argv, **kwargs):
        if run.call_count == failure_stage + 1:
            raise subprocess.TimeoutExpired(argv, kwargs['timeout'])
        return NS(stdout='known-good', returncode=0)
    run.side_effect = invoke
    assert manager._auto_build() is False
    assert run.call_count == failure_stage + 1
    if failure_stage >= 2:
        close.assert_called_once_with(42)
        assert flock.call_args_list[-1].args == (42, asha.fcntl.LOCK_UN)
    else:
        opened.assert_not_called(); close.assert_not_called()


def test_commit_mismatch_still_prevents_configure_or_build(build_io):
    run, opened, close, flock, mkdir = build_io
    cfg, settings = build_settings()
    run.return_value = NS(stdout='unexpected', returncode=0)
    assert asha.AshaProcessManager(settings, Mock())._auto_build() is False
    assert run.call_count == 2
    opened.assert_not_called(); mkdir.assert_not_called()


def test_build_disabled_performs_no_side_effects(build_io):
    run, opened, close, flock, mkdir = build_io
    cfg, settings = build_settings(); force_fields(settings, auto_build=False)
    assert asha.AshaProcessManager(settings, Mock())._auto_build() is True
    run.assert_not_called(); opened.assert_not_called(); mkdir.assert_not_called()


def test_direct_construction_none_command_uses_canonical_default(build_io):
    run, *_ = build_io
    cfg, settings = build_settings(); force_fields(settings, git_cmd=None)
    manager = asha.AshaProcessManager(settings, Mock())
    assert manager._auto_build()
    assert run.call_args_list[0].args[0][:2] == ['git', 'clone']


@pytest.mark.parametrize('key', KEYS)
@pytest.mark.parametrize('value', [0., -.5, float('nan'), float('inf'), 'random:1-2'])
def test_invalid_timeout_is_rejected_by_preflight(key, value):
    cfg = config(); cfg.set(key, value)
    assert any(key in error for error in ConfigValidator.validate(cfg, CONFIG_SCHEMA))


@pytest.mark.parametrize('field', ['clone_timeout', 'revision_timeout', 'configure_timeout', 'build_timeout', 'lock_timeout', 'lock_poll_interval'])
@pytest.mark.parametrize('value', [0., float('inf'), None, True])
def test_invalid_direct_build_budget_rejected_before_any_io(build_io, field, value):
    run, opened, close, flock, mkdir = build_io
    cfg, settings = build_settings(); force_fields(settings, **{field: value})
    with pytest.raises(ValueError):
        asha.AshaProcessManager(settings, Mock())
    run.assert_not_called(); opened.assert_not_called(); mkdir.assert_not_called()


@pytest.mark.parametrize('field,key', [('git_cmd', 'ASHA_BUILD.GIT_CMD'),
    ('git_rev_parse_cmd', 'ASHA_BUILD.GIT_REV_PARSE_CMD'),
    ('cmake_cmd', 'ASHA_BUILD.CMAKE_CMD'), ('make_cmd', 'ASHA_BUILD.MAKE_CMD')])
@pytest.mark.parametrize('value', [[], [''], ['tool\x00invalid']])
def test_explicit_invalid_command_is_not_replaced_by_default(build_io, field, key, value):
    run, opened, close, flock, mkdir = build_io
    cfg, settings = build_settings(); force_fields(settings, **{field: value}); cfg.set(key, value)
    assert any(key in error for error in ConfigValidator.validate(cfg, CONFIG_SCHEMA))
    with pytest.raises(ValueError):
        asha.AshaProcessManager(settings, Mock())
    run.assert_not_called(); opened.assert_not_called()


def test_cleanup_uses_one_snapshot_and_does_not_retry_uncertain_unload():
    cfg = config({'LOCK': {'CLEANUP_COMMAND_TIMEOUT': .75},
                  'AUDIO': {'PACTL_CMD': 'custom-pactl', 'PACTL_UNLOAD_MODULE': ['custom-unload']}})
    settings = bootstrap_settings('lock_settings', cfg)
    run = MagicMock()
    with patch.object(lock, 'atexit', ModuleView(atexit, register=MagicMock())), \
         patch.object(lock, 'subprocess', ModuleView(subprocess, run=run)):
        manager = lock.ProcessLockManager('/unused/lock', '/unused/state', settings, Mock())
        force_fields(settings, cleanup_command_timeout=999.)
        # Frozen tuple carrier: replace instead of append.
        force_fields(settings, pactl_unload_module=settings.pactl_unload_module + ('MUTATED',)); force_fields(settings, pactl_cmd='changed')
        cfg.set('LOCK.CLEANUP_COMMAND_TIMEOUT', 888.)
        run.side_effect = [subprocess.TimeoutExpired('first', .75), NS(returncode=0)]
        manager._cleanup_leftover({'loopback_ids': [1, 1], 'module_ids': ['1', 2]})
        assert [c.args[0] for c in run.call_args_list] == [
            ['custom-pactl', 'custom-unload', '1'], ['custom-pactl', 'custom-unload', '2']]
        assert all(c.kwargs['timeout'] == .75 for c in run.call_args_list)
        assert all(c.kwargs['capture_output'] is True for c in run.call_args_list)
        assert 'outcome unknown' in manager.logger.warning.call_args_list[0].args[0]
        with pytest.raises(FrozenInstanceError):
            manager._cleanup_settings.cleanup_command_timeout = 10.


@pytest.mark.parametrize('value', [0., float('nan'), None, True])
def test_invalid_direct_cleanup_budget_precedes_registration_or_io(value):
    cfg = config(); settings = bootstrap_settings('lock_settings', cfg)
    force_fields(settings, cleanup_command_timeout=value)
    register, run = MagicMock(), MagicMock()
    with patch.object(lock, 'atexit', ModuleView(atexit, register=register)), \
         patch.object(lock, 'subprocess', ModuleView(subprocess, run=run)):
        with pytest.raises(ValueError):
            lock.ProcessLockManager('/unused/lock', '/unused/state', settings, Mock())
        register.assert_not_called(); run.assert_not_called()


@pytest.mark.parametrize('key', KEYS + ('ASHA_BUILD.GIT_CMD', 'ASHA_BUILD.GIT_REV_PARSE_CMD',
    'ASHA_BUILD.CMAKE_CMD', 'ASHA_BUILD.MAKE_CMD', 'ASHA.CMAKE_ARGS', 'ASHA.MAKE_ARGS',
    'AUDIO.PACTL_CMD', 'AUDIO.PACTL_UNLOAD_MODULE'))
def test_cached_budget_change_requires_full_session_restart(key):
    from asha_manager.config.change_handler import ConfigChangeHandler
    assert ConfigChangeHandler(None, None, None).classify(key) == 'session_restart'


@pytest.mark.parametrize('release_lock', [False, True])
def test_build_lock_has_its_own_captured_deadline_and_poll_slice(build_io, release_lock):
    from test_bluetooth_startup import Clock
    run, opened, close, flock, mkdir = build_io
    cfg, settings = build_settings()
    cfg.set('ASHA_BUILD.LOCK_TIMEOUT', .13)
    cfg.set('ASHA_BUILD.LOCK_POLL_INTERVAL', .08)
    settings = bootstrap_settings('process_settings', cfg)
    manager = asha.AshaProcessManager(settings, Mock())
    force_fields(settings, lock_timeout=99.); force_fields(settings, lock_poll_interval=99.)
    clock = Clock(); attempts = []
    def attempt(fd, operation):
        if operation == asha.fcntl.LOCK_UN:
            return
        assert operation == asha.fcntl.LOCK_EX | asha.fcntl.LOCK_NB
        attempts.append(clock.t)
        if not release_lock or len(attempts) == 1:
            raise BlockingIOError('busy')
    flock.side_effect = attempt
    sleep = MagicMock(side_effect=clock.sleep)
    with patch.object(asha, 'time', ModuleView(time, monotonic=MagicMock(side_effect=clock.now), sleep=sleep)):
        assert manager._auto_build() is release_lock
    assert attempts == [0., .08]
    if release_lock:
        assert clock.t == pytest.approx(.08)
        assert run.call_count == 4
        assert flock.call_args_list[-1].args == (42, asha.fcntl.LOCK_UN)
    else:
        assert clock.t == pytest.approx(.13)
        assert [c.args[0] for c in sleep.call_args_list] == pytest.approx([.08, .05])
        assert run.call_count == 2  # no configure/build, and never unlock an unowned lock
        assert len(flock.call_args_list) == 2
    close.assert_called_once_with(42)


def test_unlock_failure_still_closes_owned_descriptor(build_io):
    run, opened, close, flock, mkdir = build_io
    cfg, settings = build_settings()
    manager = asha.AshaProcessManager(settings, Mock())
    flock.side_effect = [None, OSError('unlock failed')]
    with pytest.raises(OSError, match='unlock failed'):
        manager._auto_build()
    close.assert_called_once_with(42)

