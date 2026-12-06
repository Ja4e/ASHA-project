"""Stale-process cleanup profiles: real sweep/lock-guard paths, mocked psutil/os.kill.

No real process is enumerated or signalled; no Bluetooth, D-Bus, audio or radio
operation occurs.
"""
import math
import signal
import sys
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import MagicMock, Mock, patch
import atexit
import os
import subprocess
import threading
import time
import psutil
import pytest
from asha_manager.process import asha
from asha_manager.core import lock as lock_module
from asha_manager.app import wiring as bootstrap
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.settings import (
    ExistingSinkCleanupSettings, StaleLockOwnerSettings, AshaTerminationSignalSettings)
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.session_config import SessionConfig
from asha_manager.core.events import BackendRestartRequired, ConfigChanged
from test_configuration_rewiring import config, bootstrap_settings, force_fields
from test_no_device_startup import invoke
from _module_view import ModuleView

S = signal.Signals
TARGET = '/opt/sink/build/asha_pipewire_sink'
UID, OWN_PID = 1000, 105


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


# ---------------------------------------------------------------- sink sweep
def manager(data=None):
    cfg = config(data)
    settings = bootstrap_settings('process_settings', cfg)
    owner = asha.AshaProcessManager(settings, Mock())
    owner._target_path = TARGET  # resolved sink binary (build profile is separate)
    return cfg, settings, owner


def fake(pid, exe=None, name='other', uid=UID):
    return SimpleNamespace(info={'pid': pid, 'exe': exe, 'name': name,
                                 'uids': SimpleNamespace(real=uid)})


def sweep(owner, procs, kill_error=None):
    # Scoped to asha.py (see _module_view); ConfigResolver.get stays a process-wide guard.
    kill = MagicMock(side_effect=kill_error)
    samefile = ModuleView(os.path, samefile=MagicMock(side_effect=lambda a, b: a == b))
    with patch.object(asha, 'psutil', ModuleView(psutil, process_iter=MagicMock(side_effect=lambda attrs: iter(procs)))), \
         patch.object(asha, 'os', ModuleView(os, path=samefile, getuid=MagicMock(return_value=UID),
                                             getpid=MagicMock(return_value=OWN_PID), kill=kill)), \
         patch.object(ConfigResolver, 'get', side_effect=AssertionError('late config read')):
        owner.kill_existing()
    return [c.args for c in kill.call_args_list]


def stale_log(owner):
    return [c.args[2] for c in owner.logger.debug.call_args_list
            if c.args[1].startswith('ASHA_STALE_SIGNALLED')]


def test_unsignallable_stale_process_is_reported_and_sweep_continues():
    _, _, owner = manager()
    procs = [fake(101, exe=TARGET), fake(102, exe=TARGET)]
    calls = sweep(owner, procs, kill_error=[PermissionError(1, 'Operation not permitted'), None])
    assert [c[0] for c in calls] == [101, 102]            # one failure does not stop the sweep
    assert owner.logger.warning.call_count == 1
    assert 'pid=%s' in owner.logger.warning.call_args.args[0] and owner.logger.warning.call_args.args[1] == 101
    assert stale_log(owner) == ['pid=102 signal=SIGTERM match=exe']


def test_stale_process_that_already_exited_is_not_reported():
    _, _, owner = manager()
    sweep(owner, [fake(101, exe=TARGET)], kill_error=ProcessLookupError())
    owner.logger.warning.assert_not_called()
    assert stale_log(owner) == []


def test_sweep_uses_cached_nondefault_signal_and_name_despite_mutation():
    cfg, settings, owner = manager({'CLEANUP': {'SIGNAL': 'sigusr2', 'PROC_NAME': 'custom_sink'}})
    force_fields(settings, cleanup_signal='SIGKILL'); force_fields(settings, proc_name='asha_pipewire_sink')
    cfg._loader._file_data['CLEANUP'].update(SIGNAL='SIGINT', PROC_NAME='changed')
    procs = [fake(101, exe=TARGET, name='whatever'),        # binary identity
             fake(102, exe='/elsewhere/sink', name='custom_sink'),  # configured name
             fake(103, exe=TARGET, uid=0),                 # other real UID: skipped
             fake(104, name='asha_pipewire_sink'),         # default name no longer selected
             fake(OWN_PID, name='custom_sink'),            # this application: never
             fake(106)]
    assert sweep(owner, procs) == [(101, S.SIGUSR2), (102, S.SIGUSR2)]
    assert stale_log(owner) == ['pid=101 signal=SIGUSR2 match=exe', 'pid=102 signal=SIGUSR2 match=name']


def test_empty_name_disables_only_name_matching():
    _, _, owner = manager({'CLEANUP': {'SIGNAL': 'SIGHUP', 'PROC_NAME': ''}})
    procs = [fake(101, exe=TARGET), fake(102, name=''), fake(103, name='asha_pipewire_sink')]
    assert sweep(owner, procs) == [(101, S.SIGHUP)]


def test_registered_default_sweep_signal_and_name():
    _, _, owner = manager()
    procs = [fake(101, exe=TARGET), fake(102, name='asha_pipewire_sink'), fake(103, name='asha_pipewire_s')]
    assert sweep(owner, procs) == [(101, S.SIGTERM), (102, S.SIGTERM)]


def test_failed_delivery_is_best_effort_and_not_logged_as_signalled():
    _, _, owner = manager({'CLEANUP': {'SIGNAL': 'SIGQUIT'}})
    procs = [fake(101, exe=TARGET), fake(102, name='asha_pipewire_sink')]
    calls = sweep(owner, procs, kill_error=[ProcessLookupError, None])
    assert calls == [(101, S.SIGQUIT), (102, S.SIGQUIT)]
    assert stale_log(owner) == ['pid=102 signal=SIGQUIT match=name']


def test_start_runs_real_sweep_before_launch_with_profile_signal():
    _, _, owner = manager({'CLEANUP': {'SIGNAL': 'SIGUSR1'}, 'ASHA': {'KILL_SETTLE_DELAY': 0}})
    owner.is_running = Mock(side_effect=[True, False, False])
    owner._auto_build = Mock(return_value=False)
    kill, popen = MagicMock(), MagicMock()
    samefile = ModuleView(os.path, samefile=MagicMock(side_effect=lambda a, b: a == b))
    with patch.object(asha, 'time', ModuleView(time, sleep=MagicMock())):
        with patch.object(asha, 'psutil', ModuleView(psutil, process_iter=MagicMock(side_effect=lambda attrs: iter([fake(101, exe=TARGET)])))), \
             patch.object(asha, 'os', ModuleView(os, path=samefile, getuid=MagicMock(return_value=UID), kill=kill)), \
             patch.object(asha, 'subprocess', ModuleView(subprocess, Popen=popen)):
            assert owner.start() is None
    kill.assert_called_once_with(101, S.SIGUSR1)
    owner._auto_build.assert_called_once(); popen.assert_not_called()


def test_name_match_alone_does_not_trigger_the_sweep():
    _, _, owner = manager({'CLEANUP': {'PROC_NAME': 'custom_sink'}})
    owner._auto_build = Mock(return_value=False)
    procs = [fake(102, exe='/elsewhere/sink', name='custom_sink')]
    kill = MagicMock()
    samefile = ModuleView(os.path, samefile=MagicMock(side_effect=lambda a, b: a == b))
    with patch.object(asha, 'psutil', ModuleView(psutil, process_iter=MagicMock(side_effect=lambda attrs: iter(procs)))), \
         patch.object(asha, 'os', ModuleView(os, path=samefile, kill=kill)):
        assert owner.start() is None  # is_running() matches binary identity only
    kill.assert_not_called()


# ---------------------------------------------------------------- stale lock owner
def lock_owner(data=None):
    cfg = config(data)
    settings = bootstrap_settings('lock_settings', cfg)
    with patch.object(lock_module, 'atexit', ModuleView(atexit, register=MagicMock())):
        owner = lock_module.ProcessLockManager('/mock/lock', '/mock/state', settings, Mock())
    return cfg, settings, owner


def previous(create_delta=0.0, exe=None, cmdline=None, create_error=None):
    proc = Mock()
    proc.create_time.return_value = 1000.0 + create_delta
    if create_error is not None:
        proc.create_time.side_effect = create_error
    proc.exe.return_value = sys.executable if exe is None else exe
    proc.cmdline.return_value = cmdline if cmdline is not None else [sys.executable, '-m', 'asha_manager']
    return proc


def cleanup(owner, old, proc):
    lookup, kill, run = MagicMock(return_value=proc), MagicMock(), MagicMock()
    with patch.object(lock_module, 'psutil', ModuleView(psutil, Process=lookup)), \
         patch.object(lock_module, 'os', ModuleView(os, kill=kill)), \
         patch.object(lock_module, 'subprocess', ModuleView(subprocess, run=run)), \
         patch.object(ConfigResolver, 'get', side_effect=AssertionError('late config read')):
        owner._cleanup_leftover(old)
    run.assert_not_called()
    return lookup, [c.args for c in kill.call_args_list]


@pytest.mark.parametrize('delta,signalled', [(2.4, True), (-2.4, True), (2.5, True), (2.6, False), (-2.6, False)])
def test_lock_guard_uses_cached_nondefault_threshold_and_signal(delta, signalled):
    cfg, settings, owner = lock_owner({'CLEANUP': {'SIGNAL': 'sigusr2'}, 'LOCK': {'PID_REUSE_THRESHOLD': 2.5}})
    force_fields(settings, cleanup_signal='SIGKILL'); force_fields(settings, pid_reuse_threshold=99.0)
    cfg._loader._file_data['LOCK']['PID_REUSE_THRESHOLD'] = 0.0
    _, calls = cleanup(owner, {'pid': 4242, 'start_time': 1000.0}, previous(delta))
    assert calls == ([(4242, S.SIGUSR2)] if signalled else [])
    if signalled:
        owner.logger.info.assert_called_once_with(
            'Lock acquire: signalled previous instance PID %s with %s', 4242, 'SIGUSR2')


@pytest.mark.parametrize('threshold,delta,signalled', [
    (None, 1.0, True), (None, 1.001, False), (0, 0.0, True), (0, 0.001, False)])
def test_default_and_zero_tolerance_keep_strict_comparison(threshold, delta, signalled):
    data = None if threshold is None else {'LOCK': {'PID_REUSE_THRESHOLD': threshold}}
    _, _, owner = lock_owner(data)
    _, calls = cleanup(owner, {'pid': 4242, 'start_time': 1000.0}, previous(delta))
    assert calls == ([(4242, S.SIGTERM)] if signalled else [])


@pytest.mark.parametrize('proc', [previous(exe='/usr/bin/other'), previous(cmdline=['python3', 'unrelated.py']),
                                  previous(create_error=psutil.NoSuchProcess(4242))])
def test_remaining_identity_guards_still_precede_the_signal(proc):
    _, _, owner = lock_owner({'CLEANUP': {'SIGNAL': 'SIGUSR2'}})
    _, calls = cleanup(owner, {'pid': 4242, 'start_time': 1000.0}, proc)
    assert calls == []


@pytest.mark.parametrize('old,proc', [
    ({'pid': 4242, 'start_time': 'corrupt'}, previous()),
    ({'pid': 4242, 'start_time': None}, previous()),
    ({'pid': 4242, 'start_time': 1000.0}, previous(create_error=psutil.AccessDenied(4242)))])
def test_guard_that_cannot_be_evaluated_withholds_signal(old, proc):
    # Previously these fell through to the kill without exe/cmdline checks.
    _, _, owner = lock_owner({'CLEANUP': {'SIGNAL': 'SIGUSR2'}})
    _, calls = cleanup(owner, old, proc)
    assert calls == []
    message, pid, _exc = owner.logger.warning.call_args.args
    assert 'not signalled' in message and pid == 4242


@pytest.mark.parametrize('old', [{}, {'pid': 0}, {'pid': None}, {'pid': 'OWN'}])
def test_absent_or_own_pid_is_never_looked_up_or_signalled(old):
    _, _, owner = lock_owner({'CLEANUP': {'SIGNAL': 'SIGUSR2'}})
    if old.get('pid') == 'OWN':
        old = {'pid': lock_module.os.getpid(), 'start_time': 1000.0}
    lookup, calls = cleanup(owner, old, previous())
    lookup.assert_not_called(); assert calls == []


def test_fresh_acquire_reaches_stale_owner_signal_through_real_path():
    _, _, owner = lock_owner({'CLEANUP': {'SIGNAL': 'SIGHUP'}, 'LOCK': {'PID_REUSE_THRESHOLD': 0.5}})
    owner._read_old_state = Mock(return_value={'pid': 4242, 'start_time': 1000.0})
    owner._write_state = Mock()
    kill = MagicMock()
    with patch.object(lock_module, 'os', ModuleView(os, open=MagicMock(return_value=17), kill=kill)), \
         patch.object(lock_module, 'fcntl', ModuleView(lock_module.fcntl, fcntl=MagicMock(), flock=MagicMock())), \
         patch.object(lock_module, 'threading', ModuleView(threading, Thread=MagicMock())), \
         patch.object(lock_module, 'psutil', ModuleView(psutil, Process=MagicMock(return_value=previous(0.4)))):
        assert owner.acquire()
    kill.assert_called_once_with(4242, S.SIGHUP)


# ---------------------------------------------------------------- validation
@pytest.mark.parametrize('raw,name,member', [
    ('sigterm', 'SIGTERM', S.SIGTERM), ('SIGIOT', 'SIGIOT', S.SIGABRT), ('sigrtmin', 'SIGRTMIN', S.SIGRTMIN)])
def test_case_insensitive_names_and_aliases_resolve_identically_for_both_owners(raw, name, member):
    for profile in (ExistingSinkCleanupSettings(cleanup_signal=raw), StaleLockOwnerSettings(cleanup_signal=raw)):
        assert profile.cleanup_signal == name and profile.cleanup_signum is member


def test_both_owners_capture_the_same_resolved_signal_from_one_source():
    cfg = config({'CLEANUP': {'SIGNAL': 'SigQuit'}})
    process_owner = asha.AshaProcessManager(bootstrap_settings('process_settings', cfg), Mock())
    with patch.object(lock_module, 'atexit', ModuleView(atexit, register=MagicMock())):
        lock = lock_module.ProcessLockManager('/mock/lock', '/mock/state',
                                              bootstrap_settings('lock_settings', cfg), Mock())
    assert process_owner._existing_cleanup_settings.cleanup_signum is S.SIGQUIT
    assert lock._stale_owner_settings.cleanup_signum is S.SIGQUIT


BAD_SIGNALS = ['SIGNOPE', '', '15', 15, None, ' SIGTERM', 'SIG_DFL', 'SIG_IGN', 'NSIG', 'SIG_BLOCK', 'ITIMER_REAL']


@pytest.mark.parametrize('field,bad', [('cleanup_signal', b) for b in BAD_SIGNALS] +
                         [('proc_name', b) for b in (None, 5, ['asha_pipewire_sink'], 'asha\0sink')])
def test_invalid_direct_sweep_values_rejected_before_manager_resources(field, bad):
    settings = bootstrap_settings('process_settings', config())
    force_fields(settings, **{field: bad})
    lock = MagicMock()
    with patch.object(asha, 'threading', ModuleView(threading, Lock=lock)):
        with pytest.raises(ValueError):
            asha.AshaProcessManager(settings, Mock())
    lock.assert_not_called()


@pytest.mark.parametrize('field,bad', [('cleanup_signal', b) for b in BAD_SIGNALS] +
                         [('pid_reuse_threshold', b) for b in (-0.1, math.nan, math.inf, True, '1.0', None, 10 ** 400)])
def test_invalid_direct_lock_values_rejected_before_lock_resources(field, bad):
    settings = bootstrap_settings('lock_settings', config())
    force_fields(settings, **{field: bad})
    mutex, register = MagicMock(), MagicMock()
    with patch.object(lock_module, 'threading', ModuleView(threading, RLock=mutex)), \
         patch.object(lock_module, 'atexit', ModuleView(atexit, register=register)):
        with pytest.raises(ValueError):
            lock_module.ProcessLockManager('/mock/lock', '/mock/state', settings, Mock())
    mutex.assert_not_called(); register.assert_not_called()


@pytest.mark.parametrize('section,key,bad,carriers', [
    ('CLEANUP', 'SIGNAL', 'SIGNOPE', ('process_settings', 'lock_settings')),
    ('CLEANUP', 'SIGNAL', 15, ('process_settings', 'lock_settings')),
    ('CLEANUP', 'SIGNAL', '', ('process_settings', 'lock_settings')),
    ('CLEANUP', 'PROC_NAME', 5, ('process_settings',)),
    ('CLEANUP', 'PROC_NAME', 'asha\0sink', ('process_settings',)),
    ('LOCK', 'PID_REUSE_THRESHOLD', -1, ('lock_settings',)),
    ('LOCK', 'PID_REUSE_THRESHOLD', 'nan', ('lock_settings',)),
    ('LOCK', 'PID_REUSE_THRESHOLD', 'bad', ('lock_settings',)),
    ('LOCK', 'PID_REUSE_THRESHOLD', True, ('lock_settings',))])
def test_invalid_source_values_fail_preflight_once_and_bootstrap_carriers(section, key, bad, carriers):
    cfg = config({section: {key: bad}})
    errors = ConfigValidator.validate(cfg, CONFIG_SCHEMA)
    profile_errors = [e for e in errors if e.startswith('Stale-process cleanup:')]
    assert len(profile_errors) == 1 and f'{section}.{key}' in profile_errors[0]
    profiles = {'process_settings': ExistingSinkCleanupSettings, 'lock_settings': StaleLockOwnerSettings}
    for carrier in carriers:
        with pytest.raises(ValueError):
            profiles[carrier].capture(bootstrap_settings(carrier, cfg))


@pytest.mark.parametrize('data,key', [
    ({'CLEANUP': {'SIGNAL': 'SIGNOPE'}}, 'CLEANUP.SIGNAL'),
    ({'CLEANUP': {'PROC_NAME': 7}}, 'CLEANUP.PROC_NAME'),
    ({'LOCK': {'PID_REUSE_THRESHOLD': -0.5}}, 'LOCK.PID_REUSE_THRESHOLD')])
def test_entry_point_rejects_before_lock_process_or_bluetooth_effects(tmp_path, capsys, data, key):
    with patch.object(bootstrap, 'ProcessLockManager') as locks, \
         patch.object(bootstrap, 'AshaProcessManager') as managers:
        assert invoke(tmp_path, {**data, 'APP': {'PRIMARY_DEVICES': ['Aid']}}) != 0
    locks.assert_not_called(); managers.assert_not_called()
    assert key in capsys.readouterr().err


def test_empty_name_and_zero_tolerance_are_valid_sources():
    cfg = config({'CLEANUP': {'PROC_NAME': ''}, 'LOCK': {'PID_REUSE_THRESHOLD': 0}})
    assert not [e for e in ConfigValidator.validate(cfg, CONFIG_SCHEMA)
                if 'CLEANUP' in e or 'PID_REUSE' in e or 'Stale-process' in e]
    assert ExistingSinkCleanupSettings.from_config(cfg).proc_name == ''
    assert StaleLockOwnerSettings.from_config(cfg).pid_reuse_threshold == 0.0


def test_registered_defaults_unchanged():
    assert (DEFAULTS['CLEANUP']['SIGNAL'], DEFAULTS['CLEANUP']['PROC_NAME'],
            DEFAULTS['LOCK']['PID_REUSE_THRESHOLD']) == ('SIGTERM', 'asha_pipewire_sink', 1.0)
    sweep_profile = ExistingSinkCleanupSettings.from_config(config())
    lock_profile = StaleLockOwnerSettings.from_config(config())
    assert sweep_profile == ExistingSinkCleanupSettings() and lock_profile == StaleLockOwnerSettings()
    assert (sweep_profile.cleanup_signum, sweep_profile.proc_name) == (S.SIGTERM, 'asha_pipewire_sink')
    assert (lock_profile.cleanup_signum, lock_profile.pid_reuse_threshold) == (S.SIGTERM, 1.0)
    # Carriers without the attributes (minimal doubles) get the same defaults.
    assert ExistingSinkCleanupSettings.capture(SimpleNamespace()) == sweep_profile
    assert StaleLockOwnerSettings.capture(SimpleNamespace()) == lock_profile


def test_shared_signal_rule_keeps_termination_profile_messages():
    with pytest.raises(ValueError, match=r'^ASHA\.FORCE_KILL_SIGNAL requires a signal name of this platform'):
        AshaTerminationSignalSettings(force_kill_signal='SIG_DFL')
    with pytest.raises(ValueError, match=r'^CLEANUP\.SIGNAL requires a signal name of this platform'):
        StaleLockOwnerSettings(cleanup_signal='SIG_DFL')


# ---------------------------------------------------------------- precedence / refresh
CASES = [
    (ExistingSinkCleanupSettings, 'cleanup_signal', 'CLEANUP.SIGNAL', '--cleanup-signal',
     ('SIGUSR1', 'SIGUSR2', 'SIGHUP', 'SIGQUIT')),
    (StaleLockOwnerSettings, 'cleanup_signal', 'CLEANUP.SIGNAL', '--cleanup-signal',
     ('SIGUSR1', 'SIGUSR2', 'SIGHUP', 'SIGQUIT')),
    (ExistingSinkCleanupSettings, 'proc_name', 'CLEANUP.PROC_NAME', '--cleanup-proc-name',
     ('json_sink', 'cli_sink', 'env_sink', 'overlay_sink')),
    (StaleLockOwnerSettings, 'pid_reuse_threshold', 'LOCK.PID_REUSE_THRESHOLD', '--lock-pid-reuse-threshold',
     (4.0, 3.0, 2.0, 1.5)),
    (StaleLockOwnerSettings, 'pid_reuse_threshold', 'LOCK.PID_REUSE_THRESHOLD', '--lock-pid-threshold',
     (4.0, 3.0, 2.0, 1.5))]


@pytest.mark.parametrize('profile,name,key,flag,tiers', CASES)
def test_precedence_overlay_immutable_and_classification(profile, name, key, flag, tiers):
    json_value, cli_value, env_value, overlay_value = tiers
    section, option = key.split('.')
    cfg = config({section: {option: json_value}}, [f'{flag}={cli_value}'])
    with patch.dict('os.environ', {'ASHA_' + key.replace('.', '_'): str(env_value)}):
        old = profile.from_config(cfg)
    assert getattr(old, name) == env_value
    assert getattr(profile.from_config(cfg), name) == cli_value
    assert getattr(profile.from_config(config({section: {option: json_value}})), name) == json_value
    overlay = SessionConfig(cfg)
    overlay.set(key, overlay_value)
    assert getattr(profile.from_config(overlay), name) == overlay_value
    assert getattr(old, name) == env_value
    with pytest.raises(FrozenInstanceError):
        setattr(old, name, overlay_value)


@pytest.mark.parametrize('key,old,new', [('CLEANUP.SIGNAL', 'SIGTERM', 'SIGUSR2'),
                                         ('CLEANUP.PROC_NAME', 'asha_pipewire_sink', 'custom_sink'),
                                         ('LOCK.PID_REUSE_THRESHOLD', 1.0, 2.5)])
def test_change_requires_session_restart_and_requests_no_backend_restart(key, old, new):
    bus = Mock()
    handler = ConfigChangeHandler(bus, Mock(), Mock())
    assert handler.classify(key) == 'session_restart'
    assert handler.handle_change(key, old, new, source='test') is False
    events = [c.args[0] for c in bus.publish.call_args_list]
    assert not any(isinstance(e, BackendRestartRequired) for e in events)
    assert [(e.applied_live, e.restart_backend) for e in events if isinstance(e, ConfigChanged)] == [(False, False)]

