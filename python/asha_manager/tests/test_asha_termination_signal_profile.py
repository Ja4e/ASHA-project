"""Termination-signal profile: real terminate()/stop() paths, mocked signals/waits."""
import signal
import subprocess
import threading
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import MagicMock, Mock, patch
import pytest
from asha_manager.process import asha
from asha_manager.bluetooth import asha_monitor as monitor_module
from asha_manager.bluetooth.asha_monitor import AshaMonitor
from asha_manager.config.settings import AshaTerminationSignalSettings
from asha_manager.config.loader import ConfigResolver, ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.session_config import SessionConfig
from test_configuration_rewiring import config, bootstrap_settings, force_fields
from test_gatt_trigger_session import _monitor_settings

S = signal.Signals
CUSTOM = {'TERMINATE_SIGNAL': 'sigusr2', 'FORCE_KILL_SIGNAL': 'SIGQUIT',
          'SHUTDOWN_SIGNAL': 'SigHup', 'SHUTDOWN_GRACE_TIMEOUT': .37}


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ', {}, clear=True):
        yield


def manager(values=None):
    cfg = config({'ASHA': dict(values or {})})
    settings = bootstrap_settings('process_settings', cfg)
    return cfg, settings, asha.AshaProcessManager(settings, Mock())


def run_terminate(owner, probes_alive, wait_error=None):
    calls = []
    def target(pid, sig):
        calls.append(sig)
        if sig == 0 and not probes_alive:
            raise ProcessLookupError
    proc = Mock(pid=42)
    if wait_error:
        proc.wait.side_effect = wait_error
    with patch.object(owner, '_signal_target', side_effect=target), \
         patch.object(owner, 'close_session_fds'), patch.object(asha.time, 'sleep'), \
         patch.object(ConfigResolver, 'get', side_effect=AssertionError('late read')):
        owner.terminate(42, proc, 31, False)
    return calls, proc


def test_manager_terminate_uses_cached_resolved_nondefault_signals():
    cfg, settings, owner = manager({**CUSTOM, 'KILL_RETRY_COUNT': 2})
    force_fields(settings, terminate_signal='SIGINT'); force_fields(settings, force_kill_signal='SIGKILL')
    cfg._loader._file_data['ASHA'].clear()
    calls, proc = run_terminate(owner, probes_alive=True)
    assert calls == [S.SIGUSR2, 0, 0, S.SIGQUIT]
    proc.wait.assert_called_once_with(timeout=2.0)


def test_manager_terminate_skips_force_signal_when_probe_finds_child_gone():
    _, _, owner = manager({**CUSTOM, 'KILL_RETRY_COUNT': 3})
    calls, _ = run_terminate(owner, probes_alive=False)
    assert calls == [S.SIGUSR2, 0]


def test_unconfirmed_exit_warning_names_configured_signals():
    _, _, owner = manager(CUSTOM)
    run_terminate(owner, True, subprocess.TimeoutExpired('asha', 2.0))
    message, *args = owner.logger.warning.call_args.args
    assert args == [42, 'SIGUSR2', 'SIGQUIT'] and 'SIGKILL' not in message


def make_monitor(owner, logger=None):
    proc = Mock(pid=42)
    runtime = SimpleNamespace(asha_started=True, asha_handle=(42, proc, 31, False),
                              asha_lock=threading.RLock())
    context = SimpleNamespace(runtime=runtime, event_bus=Mock(), mode_override=None)
    monitor = AshaMonitor(_monitor_settings(), context, owner, None, Mock(), Mock(),
                          logger or Mock(), reconnect=False)
    monitor._stop_reader = Mock(); monitor._clear_reader_ref_if_stopped = Mock()
    monitor._close_wake_pipe = Mock()
    return monitor, runtime


@pytest.mark.parametrize('exits,expected', [
    ([False, False, False], [S.SIGHUP, S.SIGUSR2, S.SIGQUIT]),
    ([False, True], [S.SIGHUP, S.SIGUSR2]),
    ([True], [S.SIGHUP])])
def test_monitor_stop_escalation_uses_shared_profile_and_grace(exits, expected):
    _, settings, owner = manager(CUSTOM)
    # Carrier mutation between the two constructors cannot split the policy.
    force_fields(settings, shutdown_signal='SIGINT'); force_fields(settings, shutdown_grace_timeout=9.)
    logger = Mock()
    monitor, runtime = make_monitor(owner, logger)
    assert monitor._termination_signal_settings is owner._termination_signal_settings
    with patch.object(owner, 'send_signal', return_value=True) as send, \
         patch.object(owner, 'wait_exit', side_effect=exits) as wait, \
         patch.object(owner, 'close_session_fds'), patch.object(owner, 'reap'), \
         patch.object(ConfigResolver, 'get', side_effect=AssertionError('late read')):
        monitor.stop()
    assert [c.args for c in send.call_args_list] == [(42, sig) for sig in expected]
    assert [c.args[1] for c in wait.call_args_list] == [.37, 3.0, 2.0][:len(exits)]
    logged = [a for c in logger.debug.call_args_list for a in c.args[1:]]
    for sig in expected:
        assert sig.name in logged  # names, not integer text, in lifecycle logs
    assert monitor.lifecycle_info()['shutdown_signal'] == 'SIGHUP'
    assert monitor.lifecycle_info()['shutdown_grace_timeout'] == .37
    assert runtime.asha_handle is None


def test_real_send_signal_delivers_resolved_members_and_keeps_name_api():
    _, _, owner = manager(CUSTOM)
    monitor, _ = make_monitor(owner)
    with patch.object(asha.os, 'kill') as kill, \
         patch.object(owner, 'wait_exit', side_effect=[False, False, False]), \
         patch.object(owner, 'close_session_fds'), patch.object(owner, 'reap'):
        monitor.stop()
        assert owner.send_signal(7, 'sigint') is True  # historical name API unchanged
    assert [c.args for c in kill.call_args_list] == [(42, S.SIGHUP), (42, S.SIGUSR2),
                                                     (42, S.SIGQUIT), (7, S.SIGINT)]


@pytest.mark.parametrize('adapter', [SimpleNamespace(), MagicMock(),
                                     SimpleNamespace(start=lambda: None, terminate=lambda *a: None)])
def test_minimal_test_doubles_receive_canonical_defaults(adapter):
    monitor, _ = make_monitor(adapter)
    assert monitor._termination_signal_settings == AshaTerminationSignalSettings()
    assert (monitor._shutdown_signal, monitor._shutdown_grace,
            monitor._terminate_signal_name, monitor._force_kill_signal_name) == \
        ('SIGINT', 5.0, 'SIGTERM', 'SIGKILL')


def test_adapter_with_real_carrier_is_captured_and_validated_before_resources():
    settings = bootstrap_settings('process_settings', config({'ASHA': CUSTOM}))
    monitor, _ = make_monitor(SimpleNamespace(settings=settings))
    assert monitor._termination_signal_settings.shutdown_signum is S.SIGHUP
    force_fields(settings, shutdown_signal='SIGNOPE')
    with patch.object(monitor_module.threading, 'Event') as event:
        with pytest.raises(ValueError):
            make_monitor(SimpleNamespace(settings=settings))
    event.assert_not_called()


@pytest.mark.parametrize('raw,name,member', [
    ('sigterm', 'SIGTERM', S.SIGTERM), ('SIGIOT', 'SIGIOT', S.SIGABRT),
    ('sigrtmin', 'SIGRTMIN', S.SIGRTMIN)])
def test_case_insensitive_names_and_platform_aliases(raw, name, member):
    profile = AshaTerminationSignalSettings(terminate_signal=raw)
    assert profile.terminate_signal == name and profile.terminate_signum is member


@pytest.mark.parametrize('field,bad', [
    ('terminate_signal', 'SIGNOPE'), ('terminate_signal', ''), ('terminate_signal', '15'),
    ('terminate_signal', 15), ('terminate_signal', None), ('terminate_signal', ' SIGTERM'),
    ('terminate_signal', 'SIG_DFL'), ('force_kill_signal', 'NSIG'),
    ('force_kill_signal', 'SIG_BLOCK'), ('force_kill_signal', 'ITIMER_REAL'),
    ('shutdown_signal', ''), ('shutdown_grace_timeout', -1), ('shutdown_grace_timeout', float('nan')),
    ('shutdown_grace_timeout', float('inf')), ('shutdown_grace_timeout', True),
    ('shutdown_grace_timeout', threading.TIMEOUT_MAX * 2), ('shutdown_grace_timeout', '5')])
def test_invalid_direct_values_rejected_before_manager_resources(field, bad):
    settings = bootstrap_settings('process_settings', config())
    force_fields(settings, **{field: bad})
    with patch.object(asha.threading, 'Lock') as lock:
        with pytest.raises(ValueError):
            asha.AshaProcessManager(settings, Mock())
    lock.assert_not_called()


@pytest.mark.parametrize('key,bad', [
    ('TERMINATE_SIGNAL', 'SIGNOPE'), ('FORCE_KILL_SIGNAL', 9), ('SHUTDOWN_SIGNAL', ''),
    ('SHUTDOWN_GRACE_TIMEOUT', -1), ('SHUTDOWN_GRACE_TIMEOUT', 'nan'),
    ('SHUTDOWN_GRACE_TIMEOUT', 'inf'), ('SHUTDOWN_GRACE_TIMEOUT', 'bad')])
def test_invalid_source_values_fail_preflight_and_bootstrap(key, bad):
    cfg = config({'ASHA': {key: bad}})
    assert any('ASHA.' + key in e for e in ConfigValidator.validate(cfg, CONFIG_SCHEMA))
    with pytest.raises(ValueError):
        AshaTerminationSignalSettings.capture(bootstrap_settings('process_settings', cfg))


def test_registered_defaults_unchanged():
    profile = AshaTerminationSignalSettings.from_config(config())
    assert profile == AshaTerminationSignalSettings()
    assert (profile.terminate_signum, profile.force_kill_signum, profile.shutdown_signum,
            profile.shutdown_grace_timeout) == (S.SIGTERM, S.SIGKILL, S.SIGINT, 5.0)


@pytest.mark.parametrize('name', list(AshaTerminationSignalSettings.CONFIG_KEYS))
def test_precedence_overlay_immutable_and_classification(name):
    key, hint = AshaTerminationSignalSettings.CONFIG_KEYS[name]
    tiers = ('SIGUSR1', 'SIGUSR2', 'SIGHUP', 'SIGQUIT') if hint is str else (4., 3., 2., 1.)
    json_value, cli_value, env_value, overlay_value = tiers
    flag = '--' + key.lower().replace('.', '-').replace('_', '-')
    cfg = config({'ASHA': {key.split('.')[1]: json_value}}, [f'{flag}={cli_value}'])
    with patch.dict('os.environ', {'ASHA_' + key.replace('.', '_'): str(env_value)}):
        old = AshaTerminationSignalSettings.from_config(cfg)
    assert getattr(old, name) == env_value
    assert getattr(AshaTerminationSignalSettings.from_config(cfg), name) == cli_value
    overlay = SessionConfig(cfg)
    overlay.set(key, overlay_value)
    assert getattr(AshaTerminationSignalSettings.from_config(overlay), name) == overlay_value
    assert getattr(old, name) == env_value
    with pytest.raises(FrozenInstanceError):
        setattr(old, name, overlay_value)
    assert ConfigChangeHandler(Mock(), Mock(), Mock()).classify(key) == 'session_restart'

