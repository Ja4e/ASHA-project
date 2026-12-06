"""User-selected post-disappearance replacement gap; fake signals/time/children."""
from unittest.mock import Mock,patch
import threading
import pytest
from asha_manager.process import asha
from asha_manager.config.loader import ConfigResolver,ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.settings import AshaCleanupTimingSettings
from asha_manager.config.change_handler import ConfigChangeHandler
from test_asha_cleanup_timing_profiles import manager
from test_configuration_rewiring import config,bootstrap_settings, force_fields
from test_bluetooth_startup import Clock

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True):yield

@pytest.mark.parametrize('delay',[0.,.37,1.,2.5])
@pytest.mark.parametrize('group',[False,True])
def test_gap_reaches_real_start_before_popen_and_is_independent_of_spawn_settling(delay,group):
    cfg,settings,m=manager({'KILL_SETTLE_DELAY':delay,'USE_PROCESS_GROUP':group,'USE_PTY':False,'STARTUP_DELAY':.08})
    events=[];clock=Clock()
    m.is_running=Mock(side_effect=[True,False,False])
    m.kill_existing=Mock(side_effect=lambda:events.append('cleanup'))
    m._auto_build=Mock(side_effect=lambda:events.append('build-check') or True)
    m._get_target_path=Mock(return_value='/fake-sink')
    proc=Mock(pid=42);proc.stdout.fileno.return_value=31;proc.poll.return_value=None
    def sleep(seconds):events.append(('sleep',seconds));clock.sleep(seconds)
    def spawn(*args,**kwargs):events.append(('spawn',clock.t));return proc
    force_fields(settings, kill_settle_delay=99);cfg._loader._file_data['ASHA']['KILL_SETTLE_DELAY']=88
    with patch.object(asha.time,'sleep',side_effect=sleep),patch.object(asha.time,'monotonic',side_effect=clock.now),patch.object(asha.subprocess,'Popen',side_effect=spawn) as popen,patch.object(asha.fcntl,'fcntl',return_value=0),patch.object(ConfigResolver,'get',side_effect=AssertionError('operational lookup')):
        assert m.start()==(42,proc,31,False)
    assert events==['cleanup']+([('sleep',delay)] if delay else [])+['build-check',('spawn',delay),('sleep',.08)]
    assert popen.call_args.kwargs['start_new_session'] is group
    assert (42 in m._owned_groups) is group
    assert clock.t==pytest.approx(delay+.08)

@pytest.mark.parametrize('delay',[0.,.41,1.])
def test_no_old_process_skips_replacement_gap(delay):
    _,_,m=manager({'KILL_SETTLE_DELAY':delay})
    m.is_running=Mock(return_value=False);m.kill_existing=Mock();m._auto_build=Mock(return_value=False)
    with patch.object(asha.time,'sleep') as sleep:assert m.start() is None
    sleep.assert_not_called();m.kill_existing.assert_not_called();m._auto_build.assert_called_once()


def test_disappearance_poll_and_gap_have_distinct_budgets():
    _,_,m=manager({'KILL_EXISTING_DEADLINE':.25,'KILL_POLL_INTERVAL':.1,'KILL_SETTLE_DELAY':.4})
    clock=Clock();m.is_running=Mock(side_effect=[True,True,False,False]);m.kill_existing=Mock();m._auto_build=Mock(return_value=False)
    with patch.object(asha.time,'sleep',side_effect=clock.sleep) as sleep,patch.object(asha.time,'monotonic',side_effect=clock.now):
        assert m.start() is None
    assert [c.args[0] for c in sleep.call_args_list]==[.1,.4]
    assert clock.t==pytest.approx(.5)  # gap is not charged to disappearance deadline


def test_timeout_refuses_start_without_gap_or_build():
    _,_,m=manager({'KILL_EXISTING_DEADLINE':.25,'KILL_POLL_INTERVAL':.2,'KILL_SETTLE_DELAY':9.})
    clock=Clock();m.is_running=Mock(return_value=True);m.kill_existing=Mock();m._auto_build=Mock()
    with patch.object(asha.time,'sleep',side_effect=clock.sleep) as sleep,patch.object(asha.time,'monotonic',side_effect=clock.now),patch.object(asha.subprocess,'Popen') as spawn:
        assert m.start() is None
    assert [c.args[0] for c in sleep.call_args_list]==pytest.approx([.2,.05])
    m._auto_build.assert_not_called();spawn.assert_not_called()


def test_disappearance_followed_by_reappearance_at_final_check_has_no_gap():
    _,_,m=manager({'KILL_SETTLE_DELAY':.4})
    m.is_running=Mock(side_effect=[True,False,True]);m.kill_existing=Mock();m._auto_build=Mock()
    with patch.object(asha.time,'sleep') as sleep:assert m.start() is None
    sleep.assert_not_called();m._auto_build.assert_not_called()


def test_terminal_terminate_and_wait_exit_do_not_consume_replacement_gap():
    _,_,m=manager({'KILL_SETTLE_DELAY':9.,'KILL_RETRY_COUNT':0})
    proc=Mock(pid=42);m.close_session_fds=Mock()
    with patch.object(m,'_signal_target'),patch.object(asha.time,'sleep') as sleep:
        m.terminate(42,proc,None,False)
        assert m.wait_exit(proc,.1) is True
    sleep.assert_not_called()

@pytest.mark.parametrize('bad',[-1.,True,'nan','inf','invalid',threading.TIMEOUT_MAX*2])
def test_invalid_source_and_overlay_reject_before_owner_resources(bad):
    cfg=config({'ASHA':{'KILL_SETTLE_DELAY':bad}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    session=SessionConfig(config());session.set('ASHA.KILL_SETTLE_DELAY',bad)
    assert ConfigValidator.validate(session,CONFIG_SCHEMA)
    with pytest.raises(ValueError):AshaCleanupTimingSettings.from_config(session)
    settings=bootstrap_settings('process_settings',cfg)
    with patch.object(asha.threading,'Lock') as lock,patch.object(asha.subprocess,'Popen') as spawn:
        with pytest.raises(ValueError):asha.AshaProcessManager(settings,Mock())
        lock.assert_not_called();spawn.assert_not_called()


def test_env_cli_precedence_default_activation_and_pending_reconstruction():
    cfg=config({'ASHA':{'KILL_SETTLE_DELAY':.8}},argv=['--asha-kill-settle-delay=.6'])
    with patch.dict('os.environ',{'ASHA_ASHA_KILL_SETTLE_DELAY':'.3'}):
        m=asha.AshaProcessManager(bootstrap_settings('process_settings',cfg),Mock())
    m.is_running=Mock(side_effect=[True,False,False]);m.kill_existing=Mock();m._auto_build=Mock(return_value=False)
    with patch.object(asha.time,'sleep') as sleep:m.start()
    sleep.assert_called_once_with(.3)
    assert AshaCleanupTimingSettings.from_config(config()).kill_settle_delay==1.
    session=SessionConfig(cfg);session.set('ASHA.KILL_SETTLE_DELAY',.9)
    assert AshaCleanupTimingSettings.from_config(session).kill_settle_delay==.9
    assert m._cleanup_timing.kill_settle_delay==.3
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify('ASHA.KILL_SETTLE_DELAY')=='session_restart'

