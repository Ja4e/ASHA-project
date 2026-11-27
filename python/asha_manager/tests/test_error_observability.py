"""Formerly silent best-effort failures are logged; control flow is unchanged.

Each case drives the real code path with filesystem, signal and process
effects mocked, then checks both the new log record (level, traceback) and
that the surrounding behaviour matches the previous silent handling.
"""
import os
import signal
import sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

import pytest

from asha_manager.core import lock as lock_module
from asha_manager.process import asha
from test_configuration_rewiring import config, bootstrap_settings


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def lock_owner(data=None):
    settings = bootstrap_settings('lock_settings', config(data))
    with patch.object(lock_module.atexit, 'register'):
        owner = lock_module.ProcessLockManager('/mock/lock', '/mock/state', settings, Mock())
    return owner


def messages(method):
    return [c.args[0] for c in method.call_args_list]


# ------------------------------------------------------------ inherited lock reclaim
def reclaim(owner, stat_error=None):
    stat = SimpleNamespace(st_ino=1, st_dev=2)
    env = {owner._env_lock_fd_key: '17', owner._env_lock_path_key: '/mock/lock'}
    fstat = Mock(return_value=stat, side_effect=stat_error)
    owner._write_state = Mock()
    with patch.dict('os.environ', env), \
         patch.object(lock_module.os, 'open', return_value=23) as opened, \
         patch.object(lock_module.os, 'stat', return_value=stat), \
         patch.object(lock_module.os, 'fstat', fstat), \
         patch.object(lock_module.fcntl, 'fcntl'), \
         patch.object(lock_module.fcntl, 'flock'), \
         patch.object(lock_module.threading, 'Thread'):
        assert owner.acquire()
    return opened


@pytest.mark.parametrize('step,text', [
    ('_read_old_state', 'Lock reclaim: error reading old state file'),
    ('_cleanup_leftover', 'Lock reclaim: error cleaning up leftover pactl modules'),
    ('_restore_latencies', 'Lock reclaim: error restoring persisted volumes/latencies'),
])
def test_reclaim_step_failure_is_logged_and_reclaim_still_completes(step, text):
    owner = lock_owner()
    owner._read_old_state = Mock(return_value={})
    owner._cleanup_leftover = Mock()
    owner._restore_latencies = Mock()
    setattr(owner, step, Mock(side_effect=RuntimeError('boom')))
    opened = reclaim(owner)
    assert owner._lock_fd == 17, 'inherited descriptor adopted as before'
    opened.assert_not_called()
    warnings = [c for c in owner.logger.warning.call_args_list if c.args[0] == text]
    assert len(warnings) == 1 and warnings[0].kwargs == {'exc_info': True}


def test_reclaim_success_logs_no_warning():
    owner = lock_owner()
    owner._read_old_state = Mock(return_value={})
    owner._cleanup_leftover = Mock()
    reclaim(owner)
    owner.logger.warning.assert_not_called()


def test_unadoptable_handoff_is_logged_then_acquires_normally():
    owner = lock_owner()
    owner._read_old_state = Mock(return_value={})
    owner._cleanup_leftover = Mock()
    opened = reclaim(owner, stat_error=OSError(9, 'Bad file descriptor'))
    opened.assert_called_once()
    assert owner._lock_fd == 23, 'normal acquisition path used, as before'
    handoff = [c for c in owner.logger.warning.call_args_list
               if c.args[0].startswith('Lock acquire: inherited lock handoff')]
    assert len(handoff) == 1
    assert handoff[0].args[1] == '17' and handoff[0].kwargs == {'exc_info': True}


# ------------------------------------------------------------ previous-instance signal
def previous_instance():
    proc = Mock()
    proc.create_time.return_value = 1000.0
    proc.exe.return_value = sys.executable
    proc.cmdline.return_value = [sys.executable, '-m', 'asha_manager']
    return proc


def signal_previous(owner, kill_error=None):
    with patch.object(lock_module.psutil, 'Process', return_value=previous_instance()), \
         patch.object(lock_module.os, 'kill', side_effect=kill_error) as kill, \
         patch.object(lock_module.subprocess, 'run') as run:
        owner._cleanup_leftover({'pid': 4242, 'start_time': 1000.0})
    run.assert_not_called()
    kill.assert_called_once_with(4242, owner._stale_owner_settings.cleanup_signum)


def test_signal_to_already_exited_previous_instance_is_debug_only():
    owner = lock_owner()
    signal_previous(owner, ProcessLookupError(3, 'No such process'))
    owner.logger.warning.assert_not_called()
    owner.logger.info.assert_not_called()
    assert 'Lock acquire: previous instance PID %s already exited' in messages(owner.logger.debug)


def test_signal_failure_to_previous_instance_is_warned_with_signal_name():
    owner = lock_owner({'CLEANUP': {'SIGNAL': 'sigusr2'}})
    signal_previous(owner, PermissionError(1, 'Operation not permitted'))
    owner.logger.info.assert_not_called()
    (warning,) = owner.logger.warning.call_args_list
    assert warning.args[:3] == ('Lock acquire: could not signal previous instance PID %s with %s: %s',
                                4242, owner._stale_owner_settings.cleanup_signal)
    assert isinstance(warning.args[3], PermissionError)


def test_successful_signal_to_previous_instance_unchanged():
    owner = lock_owner()
    signal_previous(owner)
    owner.logger.warning.assert_not_called()
    assert 'Lock acquire: signalled previous instance PID %s with %s' in messages(owner.logger.info)


# ------------------------------------------------------------ release
def release(owner, remove_error):
    owner._held = True
    owner._lock_fd = None
    owner._flush_thread = None
    owner._write_state = Mock()
    with patch.object(lock_module.os, 'remove', side_effect=remove_error) as remove:
        owner.release()
    return [c.args[0] for c in remove.call_args_list]


def test_release_missing_files_stay_silent():
    owner = lock_owner()
    removed = release(owner, FileNotFoundError(2, 'No such file'))
    # state first, then the lock file: both while the lock is still held
    assert removed == ['/mock/state', '/mock/lock']
    owner.logger.warning.assert_not_called()
    owner.logger.debug.assert_not_called()
    assert owner._held is False


def test_release_unremovable_files_are_reported():
    owner = lock_owner()
    removed = release(owner, PermissionError(13, 'Permission denied'))
    assert removed == ['/mock/state', '/mock/lock'], 'lock removal still attempted after a state failure'
    assert messages(owner.logger.debug) == ['Lock release: could not remove lock file %s: %s']
    assert messages(owner.logger.warning) == ['Lock release: could not remove state file %s: %s']
    assert 'Lock released%s' in messages(owner.logger.info)
    assert owner._held is False


# ------------------------------------------------------------ corrupt state read
# _read_old_state used to swallow EVERY exception and return {},
# so a corrupt/unreadable state file silently dropped persisted volumes,
# latencies and leftover pactl module ids (the callers' own warnings were
# dead code -- the swallow happens inside).  The contract now: a MISSING
# file stays silent (first start / removed on exit -- pinned by
# test_release_missing_files_stay_silent's spirit and the acquire-path
# expectations), anything else warns once with path + exception and still
# returns {} so every caller's cleanup semantics are unchanged.
def _state_owner(tmp_path):
    settings = bootstrap_settings('lock_settings', config())
    with patch.dict('os.environ', {}, clear=True), patch.object(lock_module.atexit, 'register'):
        return lock_module.ProcessLockManager(str(tmp_path / 'asha.lock'),
                                              str(tmp_path / 'asha.state'),
                                              settings, Mock())


def test_read_old_state_missing_file_stays_silent(tmp_path):
    owner = _state_owner(tmp_path)
    assert owner._read_old_state() == {}
    owner.logger.warning.assert_not_called()
    owner.logger.error.assert_not_called()


def test_read_old_state_malformed_json_warns_with_path_and_exception(tmp_path):
    owner = _state_owner(tmp_path)
    Path(owner._state_path).write_text('{"pid": 1, "volumes":', encoding='utf-8')
    assert owner._read_old_state() == {}
    (warning,) = owner.logger.warning.call_args_list
    assert warning.args[0] == 'Lock state file %s exists but is unreadable; ignoring its contents: %s'
    assert warning.args[1] == owner._state_path
    assert isinstance(warning.args[2], Exception)


@pytest.mark.skipif(
    hasattr(os, 'geteuid') and os.geteuid() == 0,
    reason='root bypasses file-mode checks, so chmod 000 does not make the file unreadable')
def test_read_old_state_unreadable_file_warns(tmp_path):
    owner = _state_owner(tmp_path)
    state = Path(owner._state_path)
    state.write_text('{"pid": 1}', encoding='utf-8')
    state.chmod(0o000)
    try:
        assert owner._read_old_state() == {}
    finally:
        state.chmod(0o600)                    # allow tmp_path cleanup
    owner.logger.warning.assert_called_once()
    assert owner.logger.warning.call_args.args[1] == owner._state_path


def test_read_old_state_valid_file_is_silent_and_parsed(tmp_path):
    owner = _state_owner(tmp_path)
    Path(owner._state_path).write_text('{"pid": 4242, "volumes": {"AA": "0x80"}}',
                                       encoding='utf-8')
    assert owner._read_old_state() == {"pid": 4242, "volumes": {"AA": "0x80"}}
    owner.logger.warning.assert_not_called()


# ------------------------------------------------------------ ASHA terminate
def test_terminate_signal_failures_are_debug_logged_and_escalation_unchanged():
    settings = bootstrap_settings('process_settings', config({'ASHA': {'KILL_RETRY_COUNT': 2}}))
    manager = asha.AshaProcessManager(settings, Mock())
    manager.close_session_fds = Mock()
    proc = Mock(pid=42)

    def send(pid, sig):
        if sig != 0:
            raise PermissionError(1, 'Operation not permitted')

    with patch.object(manager, '_signal_target', side_effect=send) as target, \
         patch.object(asha.time, 'sleep'):
        manager.terminate(42, proc, None, False)
    assert [c.args[1] for c in target.call_args_list] == [signal.SIGTERM, 0, 0, signal.SIGKILL]
    failures = [c.args for c in manager.logger.debug.call_args_list
                if c.args[0] == 'ASHA terminate: %s to PID %s failed: %s']
    signals = manager._termination_signal_settings
    assert [f[1:3] for f in failures] == [(signals.terminate_signal, 42), (signals.force_kill_signal, 42)]
    proc.wait.assert_called_once()
    manager.close_session_fds.assert_called_once_with(proc, None, False)

