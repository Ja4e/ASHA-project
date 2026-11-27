"""Approved post-kill budget alias, without changing termination/reap algorithms."""
from types import SimpleNamespace
from unittest.mock import Mock,patch
import threading
import json
import pytest
from asha_manager.config.settings import AshaCleanupTimingSettings
from asha_manager.config.loader import ConfigResolver,ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.process import asha
from test_configuration_rewiring import config,bootstrap_settings, force_fields

ALIAS='PROCESS.FORCE_KILL_TIMEOUT';CANONICAL='ASHA.POST_SIGKILL_WAIT_TIMEOUT'
@pytest.fixture(autouse=True)
def env():
    with patch.dict('os.environ',{},clear=True):yield

@pytest.mark.parametrize('data,argv,environment,expected',[
    ({},[],{},2.),
    ({'PROCESS':{'FORCE_KILL_TIMEOUT':.11}},[],{},.11),
    ({'PROCESS':{'FORCE_KILL_TIMEOUT':.11},'ASHA':{'POST_SIGKILL_WAIT_TIMEOUT':2}},[],{},2),
    ({'ASHA':{'POST_SIGKILL_WAIT_TIMEOUT':.11}},['--process-force-kill-timeout=.22'],{},.22),
    ({},['--asha-post-sigkill-wait-timeout=.33','--process-force-kill-timeout=.22'],{},.33),
    ({},['--process-force-kill-timeout=.22','--asha-post-kill-wait=.33'],{},.33),
    ({},['--asha-post-sigkill-wait-timeout=.33'],{'ASHA_PROCESS_FORCE_KILL_TIMEOUT':'.44'},.44),
    ({},[],{'ASHA_PROCESS_FORCE_KILL_TIMEOUT':'.44','ASHA_ASHA_POST_SIGKILL_WAIT_TIMEOUT':'.55'},.55),
])
def test_tiers_both_read_directions_and_canonical_priority(data,argv,environment,expected):
    with patch.dict('os.environ',environment):
        cfg=config(data,argv)
        assert cfg.get(ALIAS,float)==cfg.get(CANONICAL,float)==expected
        assert bootstrap_settings('process_settings',cfg).post_sigkill_wait_timeout==expected

@pytest.mark.parametrize('budget',[0,.17,3.1])
def test_alias_reaches_final_wait_without_altering_signal_poll_policy(budget):
    cfg=config({'PROCESS':{'FORCE_KILL_TIMEOUT':budget},'ASHA':{'KILL_RETRY_COUNT':2,'KILL_POLL_INTERVAL':.07}})
    settings=bootstrap_settings('process_settings',cfg);owner=asha.AshaProcessManager(settings,Mock())
    force_fields(settings, post_sigkill_wait_timeout=99);cfg._loader._file_data['PROCESS']['FORCE_KILL_TIMEOUT']=88
    proc=Mock(pid=42);owner.close_session_fds=Mock()
    with patch.object(owner,'_signal_target') as signals,patch.object(asha.time,'sleep') as sleep,patch.object(ConfigResolver,'get',side_effect=AssertionError('late read')):
        owner.terminate(42,proc,None,False)
    assert [c.args[1] for c in signals.call_args_list]==[asha.signal.SIGTERM,0,0,asha.signal.SIGKILL]
    assert [c.args[0] for c in sleep.call_args_list]==[.07,.07]
    proc.wait.assert_called_once_with(timeout=budget)
    owner.close_session_fds.assert_called_once_with(proc,None,False)
    assert not owner._terminate_events
    assert AshaCleanupTimingSettings.from_config(cfg).post_sigkill_wait_timeout==88

@pytest.mark.parametrize('budget',[0,.23])
def test_monitor_inherits_owner_snapshot_for_postkill_and_single_wait_reap(budget):
    from asha_manager.bluetooth.asha_monitor import AshaMonitor
    from test_gatt_trigger_session import _monitor_settings
    cfg=config({'PROCESS':{'FORCE_KILL_TIMEOUT':budget},'ASHA':{'TERMINATE_WAIT_TIMEOUT':.13}})
    settings=bootstrap_settings('process_settings',cfg);owner=asha.AshaProcessManager(settings,Mock())
    force_fields(settings, post_sigkill_wait_timeout=99)
    proc=Mock(pid=42)
    runtime=SimpleNamespace(asha_started=True,asha_handle=(42,proc,31,False),asha_lock=threading.RLock())
    context=SimpleNamespace(runtime=runtime,event_bus=Mock(),mode_override=None)
    monitor=AshaMonitor(_monitor_settings(),context,owner,None,Mock(),Mock(),Mock(),reconnect=False)
    assert monitor._cleanup_timing is owner._cleanup_timing
    monitor._stop_reader=Mock();monitor._clear_reader_ref_if_stopped=Mock();monitor._close_wake_pipe=Mock()
    with patch.object(owner,'send_signal',return_value=True),patch.object(owner,'wait_exit',side_effect=[False,False,False]) as wait,patch.object(owner,'close_session_fds'),patch.object(owner,'reap',wraps=owner.reap) as reap,patch.object(ConfigResolver,'get',side_effect=AssertionError('late read')):
        monitor.stop()
    assert [c.args[1] for c in wait.call_args_list]==[settings.shutdown_grace_timeout,.13,budget]
    reap.assert_called_once_with(proc,budget);proc.wait.assert_called_once_with(timeout=budget)
    assert runtime.asha_handle is None and not monitor._last_lifecycle['process_exited']

@pytest.mark.parametrize('bad',[-1,True,float('nan'),float('inf'),threading.TIMEOUT_MAX*2,'random:1,2','bad'])
def test_bad_alias_value_rejected_before_manager_resources(bad):
    cfg=config({'PROCESS':{'FORCE_KILL_TIMEOUT':bad}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    settings=bootstrap_settings('process_settings',cfg)
    with patch.object(asha.threading,'Lock') as lock,patch.object(asha.subprocess,'Popen') as popen:
        with pytest.raises(ValueError):asha.AshaProcessManager(settings,Mock())
        lock.assert_not_called();popen.assert_not_called()


def test_prefix_overlay_save_and_session_classification(tmp_path):
    cfg=config({'ENV':{'PREFIX':'AID_'}})
    with patch.dict('os.environ',{'AID_PROCESS_FORCE_KILL_TIMEOUT':'.21','ASHA_ASHA_POST_SIGKILL_WAIT_TIMEOUT':'99'}):
        original=AshaCleanupTimingSettings.from_config(cfg);assert original.post_sigkill_wait_timeout==.21
        session=SessionConfig(cfg);session.set(ALIAS,.31)
        assert AshaCleanupTimingSettings.from_config(session).post_sigkill_wait_timeout==.31
        session.set(CANONICAL,.41);session.set(ALIAS,.51)
        assert session.get(ALIAS,float)==session.get(CANONICAL,float)==.41
        assert original.post_sigkill_wait_timeout==.21
        path=tmp_path/'config.json';session.save(str(path))
    data=json.loads(path.read_text());assert config(data).get(ALIAS,float)==.41
    errors,warnings=ConfigValidator.file_diagnostics(data)
    assert not errors and not any('conflicts' in w for w in warnings)     # one canonical path saved
    assert CONFIG_SCHEMA[ALIAS]==CONFIG_SCHEMA[CANONICAL]
    handler=ConfigChangeHandler(Mock(),Mock(),Mock())
    assert handler.classify(ALIAS)==handler.classify(CANONICAL)=='session_restart'

