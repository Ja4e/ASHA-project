"""Real cleanup consumers with fake time, waits and signals; no native I/O."""
from dataclasses import fields, FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock, patch
import subprocess
import threading

import pytest

from asha_manager.config.settings import AshaCleanupTimingSettings
from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.process import asha
from test_configuration_rewiring import config, bootstrap_settings, force_fields
from test_bluetooth_startup import Clock

FIELDS=tuple(f.name for f in fields(AshaCleanupTimingSettings))
KEYS=tuple(AshaCleanupTimingSettings.config_key(n) for n in FIELDS)


@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True):yield


def manager(values=None):
    cfg=config({'ASHA':values or {}})
    settings=bootstrap_settings('process_settings',cfg)
    return cfg,settings,asha.AshaProcessManager(settings,Mock())


def test_cached_nondefault_count_poll_and_reap_reach_actual_terminate():
    cfg,settings,m=manager({'KILL_RETRY_COUNT':3,'KILL_POLL_INTERVAL':.07,'POST_SIGKILL_WAIT_TIMEOUT':.42})
    proc=Mock(pid=42)
    clock=Clock()
    m.close_session_fds=Mock()
    def mutate(*args):
        force_fields(settings, kill_retry_count=99); force_fields(settings, kill_poll_interval=99)
        force_fields(settings, post_sigkill_wait_timeout=99)
        cfg._loader._file_data['ASHA']['KILL_POLL_INTERVAL']=88
    with patch.object(m,'_signal_target',side_effect=mutate) as send, \
         patch.object(asha.time,'sleep',side_effect=clock.sleep):
        m.terminate(42,proc,None,False)
    assert [c.args[1] for c in send.call_args_list]==[asha.signal.SIGTERM,0,0,0,asha.signal.SIGKILL]
    assert clock.t==pytest.approx(.21)
    proc.wait.assert_called_once_with(timeout=.42)
    m.close_session_fds.assert_called_once_with(proc,None,False)
    assert not m._terminate_events
    assert asha.AshaProcessManager(settings,Mock())._cleanup_timing.kill_retry_count==99


def test_existing_process_deadline_clips_last_sleep_and_never_launches():
    cfg,settings,m=manager({'KILL_EXISTING_DEADLINE':.25,'KILL_POLL_INTERVAL':.2})
    force_fields(settings, kill_existing_deadline=5.);force_fields(settings, kill_poll_interval=5.)
    clock=Clock();m.is_running=Mock(return_value=True);m.kill_existing=Mock();m._auto_build=Mock()
    with patch.object(asha.time,'monotonic',side_effect=clock.now), \
         patch.object(asha.time,'sleep',side_effect=clock.sleep) as sleep, \
         patch.object(asha.subprocess,'Popen') as popen:
        assert m.start() is None
    assert [c.args[0] for c in sleep.call_args_list]==pytest.approx([.2,.05])
    assert clock.t==pytest.approx(.25)
    m.kill_existing.assert_called_once();m._auto_build.assert_not_called();popen.assert_not_called()


def test_zero_existing_deadline_checks_once_without_sleep_or_launch():
    _,_,m=manager({'KILL_EXISTING_DEADLINE':0.})
    m.is_running=Mock(return_value=True);m.kill_existing=Mock();m._auto_build=Mock()
    with patch.object(asha.time,'sleep') as sleep:
        assert m.start() is None
    sleep.assert_not_called();m._auto_build.assert_not_called()


def test_duplicate_terminate_wait_uses_own_budget_without_competing_cleanup():
    _,settings,m=manager({'TERMINATE_WAIT_TIMEOUT':.125})
    evt=Mock();m._terminate_events[42]=evt
    force_fields(settings, terminate_wait_timeout=9.)
    with patch.object(m,'_signal_target') as send:
        m.terminate(42,Mock(),None,False)
    evt.wait.assert_called_once_with(timeout=.125);send.assert_not_called()
    assert m._terminate_events[42] is evt


def test_zero_retries_and_zero_reap_timeout_remain_nonblocking_phases():
    _,_,m=manager({'KILL_RETRY_COUNT':0,'POST_SIGKILL_WAIT_TIMEOUT':0.})
    proc=Mock();proc.wait.side_effect=subprocess.TimeoutExpired('fake',0)
    m.close_session_fds=Mock()
    with patch.object(m,'_signal_target') as send,patch.object(asha.time,'sleep') as sleep:
        m.terminate(42,proc,None,False)
    assert [c.args[1] for c in send.call_args_list]==[asha.signal.SIGTERM,asha.signal.SIGKILL]
    sleep.assert_not_called();proc.wait.assert_called_once_with(timeout=0.)
    m.logger.warning.assert_called_once();m.close_session_fds.assert_called_once()
    assert not m._terminate_events


def test_disappearance_skips_remaining_checks_and_escalation():
    _,_,m=manager({'KILL_RETRY_COUNT':7})
    m.close_session_fds=Mock();proc=Mock()
    with patch.object(m,'_signal_target',side_effect=[None,ProcessLookupError()]) as send, \
         patch.object(asha.time,'sleep') as sleep:
        m.terminate(42,proc,None,False)
    assert send.call_count==2;sleep.assert_not_called();proc.wait.assert_called_once()


def test_group_descendant_poll_uses_captured_interval_and_remaining_budget():
    _,settings,m=manager({'KILL_POLL_INTERVAL':.07})
    m._owned_groups.add(42);force_fields(settings, kill_poll_interval=5.)
    proc=Mock(pid=42);clock=Clock()
    with patch.object(asha.os,'killpg'),patch.object(asha.time,'monotonic',side_effect=clock.now), \
         patch.object(asha.time,'sleep',side_effect=clock.sleep) as sleep:
        assert m.wait_exit(proc,.1) is False
    assert [c.args[0] for c in sleep.call_args_list]==pytest.approx([.07,.03])
    assert clock.t==pytest.approx(.1)
    assert m._owned_groups=={42}


@pytest.mark.parametrize('name',FIELDS)
def test_immutable_profile_and_source_isolation(name):
    _,settings,m=manager()
    old=getattr(m._cleanup_timing,name)
    force_fields(settings, **{name: old+1})
    assert getattr(m._cleanup_timing,name)==old
    with pytest.raises(FrozenInstanceError):setattr(m._cleanup_timing,name,old+1)
    assert getattr(asha.AshaProcessManager(settings,Mock())._cleanup_timing,name)==old+1


@pytest.mark.parametrize('key,value',[(k,v) for k in KEYS for v in (-1,'nan','inf',True)] + [
    ('ASHA.KILL_POLL_INTERVAL',0),('ASHA.KILL_RETRY_COUNT',1.5),
    ('ASHA.KILL_RETRY_COUNT',2**80),('ASHA.TERMINATE_WAIT_TIMEOUT',threading.TIMEOUT_MAX*2)])
def test_bad_profile_rejected_before_process_side_effects(key,value):
    cfg=config({'ASHA':{key.split('.')[1]:value}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    settings=bootstrap_settings('process_settings',cfg)
    with patch.object(asha.subprocess,'Popen') as popen,patch.object(asha.os,'kill') as kill:
        with pytest.raises(ValueError):asha.AshaProcessManager(settings,Mock())
        popen.assert_not_called();kill.assert_not_called()


@pytest.mark.parametrize('name,value',[('kill_poll_interval',0),('kill_retry_count',False),
    ('terminate_wait_timeout',None),('kill_existing_deadline',10**1000)])
def test_direct_profile_domains(name,value):
    with pytest.raises(ValueError):AshaCleanupTimingSettings(**{name:value})


def test_direct_construction_defaults_are_canonical():
    assert AshaCleanupTimingSettings.from_process_settings(SimpleNamespace())==AshaCleanupTimingSettings()


def test_session_overlay_does_not_floor_fractional_retry_count():
    cfg=SessionConfig(config());cfg.set('ASHA.KILL_RETRY_COUNT',2.5)
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    with pytest.raises(ValueError):AshaCleanupTimingSettings.from_config(cfg)


def test_positive_poll_schema_is_enforced_without_whole_profile_guard():
    cfg=config({'ASHA':{'KILL_POLL_INTERVAL':0}})
    assert ConfigValidator.validate(cfg,{'ASHA.KILL_POLL_INTERVAL':CONFIG_SCHEMA['ASHA.KILL_POLL_INTERVAL']})


@pytest.mark.parametrize('key',KEYS)
def test_retained_process_manager_requires_session_reconstruction(key):
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify(key)=='session_restart'


def test_canonical_env_over_cli_reaches_actual_duplicate_wait():
    cfg=config(argv=['--asha-terminate-wait-timeout=.3'])
    with patch.dict('os.environ',{'ASHA_ASHA_TERMINATE_WAIT_TIMEOUT':'.12'}):
        m=asha.AshaProcessManager(bootstrap_settings('process_settings',cfg),Mock())
    evt=Mock();m._terminate_events[42]=evt;m.terminate(42,None,None,False)
    evt.wait.assert_called_once_with(timeout=.12)


def test_monitor_shares_owner_profile_and_passes_budgets_to_real_stop_phases():
    from asha_manager.bluetooth.asha_monitor import AshaMonitor
    from test_gatt_trigger_session import _monitor_settings
    _,settings,m=manager({'TERMINATE_WAIT_TIMEOUT':.13,'POST_SIGKILL_WAIT_TIMEOUT':.27})
    # Mutation BETWEEN constructors must not split the two owners' timing policy.
    force_fields(settings, terminate_wait_timeout=9.);force_fields(settings, post_sigkill_wait_timeout=9.)
    proc=Mock(pid=42)
    runtime=SimpleNamespace(asha_started=True,asha_handle=(42,proc,31,False),asha_lock=threading.RLock())
    context=SimpleNamespace(runtime=runtime,event_bus=Mock(),mode_override=None)
    monitor=AshaMonitor(_monitor_settings(),context,m,None,Mock(),Mock(),Mock(),reconnect=False)
    assert monitor._cleanup_timing is m._cleanup_timing
    monitor._stop_reader=Mock();monitor._clear_reader_ref_if_stopped=Mock();monitor._close_wake_pipe=Mock()
    with patch.object(m,'send_signal',return_value=True), \
         patch.object(m,'wait_exit',side_effect=[False,False,False]) as wait, \
         patch.object(m,'close_session_fds'),patch.object(m,'reap') as reap:
        monitor.stop()
    assert [c.args[1] for c in wait.call_args_list]==[settings.shutdown_grace_timeout,.13,.27]
    reap.assert_called_once_with(proc,.27)
    assert monitor._last_lifecycle['process_exited'] is False
    assert runtime.asha_handle is None

