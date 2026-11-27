"""Application policy consumers with inert services, waits, threads and exits."""
from dataclasses import FrozenInstanceError
from types import SimpleNamespace
from unittest.mock import Mock,patch
import threading
import pytest
from asha_manager.app import application as module
from asha_manager.config.settings import ApplicationRuntimeSettings
from asha_manager.config.loader import ConfigResolver,ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.session_config import SessionConfig
from asha_manager.core.state import RuntimeState
from test_configuration_rewiring import config

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True):yield


def make(data=None):
    cfg=config(data)
    objects={name:Mock() for name in ('bluetooth','audio','event_bus','logger','device_manager','connection_delay','reconnect','lock','async_manager','health')}
    objects.update(config=cfg,runtime=RuntimeState())
    objects['bluetooth'].controller_recovery=None
    services=Mock();services.get.side_effect=objects.__getitem__;services.has.return_value=False;services.iterate_services.return_value=()
    with patch.object(module.Bootstrap,'create',return_value=services),patch.object(module.Application,'_setup_signal_handlers'):
        app=module.Application(SimpleNamespace())
    return cfg,app,objects

@pytest.mark.parametrize('enabled',[True,False])
def test_death_event_uses_snapshot_without_config_reads(enabled):
    cfg,app,objects=make({'APP':{'RECONNECT':enabled}})
    cfg._loader._file_data['APP']['RECONNECT']=not enabled
    with patch.object(ConfigResolver,'get',side_effect=AssertionError('late lookup')):app._on_asha_died()
    assert app.runtime.restart_requested.is_set()==enabled
    assert app.runtime.shutdown_event.is_set()==(not enabled)

@pytest.mark.parametrize('role,key,enabled',[('primary','APP',True),('primary','APP',False),('secondary','RECONN',True),('secondary','RECONN',False)])
def test_remove_event_uses_captured_role_restart_policy(role,key,enabled):
    setting='RECONNECT' if role=='primary' else 'SECONDARY_ENABLED'
    cfg,app,objects=make({key:{setting:enabled}})
    app.device_manager.list_connected.return_value=[('mac','Aid',role)];app.device_manager.is_connected.return_value=True;app.audio.is_running.return_value=False
    cfg._loader._file_data[key][setting]=not enabled
    with patch.object(ConfigResolver,'get',side_effect=AssertionError('late lookup')):app._on_asha_remove_device('Aid')
    if role=='primary':assert app.runtime.restart_requested.is_set()==enabled
    else:assert app.reconnect_manager.start.call_count==int(enabled)
    app.device_manager.remove.assert_called_once_with('mac')

@pytest.mark.parametrize('gtk,reopen,expected',[(True,True,17),(True,False,21),(False,True,21)])
def test_lock_handoff_uses_captured_gtk_and_exit_codes(gtk,reopen,expected):
    cfg,app,objects=make({'GTK':{'ENABLED':gtk},'APP':{'EXIT_CODE_SUCCESS':17,'EXIT_CODE_LOCK_FAILED':21}})
    objects['lock'].acquire.return_value=False;objects['lock'].request_gui_reopen.return_value=reopen
    cfg._loader._file_data['GTK']['ENABLED']=not gtk
    with patch.object(ConfigResolver,'get',side_effect=AssertionError('late lookup')):assert app.run()==expected
    assert objects['lock'].request_gui_reopen.call_count==int(gtk)
    app.bluetooth.initialize_bluetooth.assert_not_called()


def test_main_loop_wait_uses_captured_tick_and_shutdown_once():
    cfg,app,_=make({'APP':{'MAIN_LOOP_TICK':.17}});cfg._loader._file_data['APP']['MAIN_LOOP_TICK']=9
    app.runtime.shutdown_event=Mock();app.runtime.shutdown_event.wait.return_value=True;app.shutdown=Mock()
    with patch.object(ConfigResolver,'get',side_effect=AssertionError('late lookup')):app._main_loop()
    app.runtime.shutdown_event.wait.assert_called_once_with(.17);app.shutdown.assert_called_once()

@pytest.mark.parametrize('failed,expected',[(False,19),(True,27)])
def test_run_result_uses_captured_success_or_startup_failure(failed,expected):
    cfg,app,objects=make({'APP':{'EXIT_CODE_SUCCESS':19,'EXIT_CODE_STARTUP_FAILED':27}})
    objects['lock'].acquire.return_value=True;objects['lock'].get_latencies.return_value={}
    app._main_loop=Mock();app.shutdown=Mock()
    if failed:app.bluetooth.initialize_bluetooth.side_effect=RuntimeError('test failure')
    with patch.object(module,'load_latencies_from_config',return_value=(None,None)),patch.object(module,'log_snapshot'),patch.object(ConfigResolver,'get',side_effect=AssertionError('late lookup')):
        assert app.run()==expected
    assert app.shutdown.call_count==int(failed)

@pytest.mark.parametrize('timeout',[.13,0,-1])
def test_terminal_watchdog_retains_nonpositive_disable_and_configured_exit(timeout):
    cfg,app,objects=make({'APP':{'SHUTDOWN_WATCHDOG_TIMEOUT':timeout,'EXIT_CODE_FORCED_SHUTDOWN':29}})
    cfg._loader._file_data['APP']['SHUTDOWN_WATCHDOG_TIMEOUT']=99
    with patch.object(module,'save_latencies_to_config'),patch.object(module,'log_snapshot'),patch.object(module.threading,'Thread') as thread,patch.object(ConfigResolver,'get',side_effect=AssertionError('late lookup')):
        app.shutdown()
        if timeout<=0:thread.assert_not_called()
        else:
            assert thread.call_args.kwargs['daemon'] is True
            callback=thread.call_args.kwargs['target']
            with patch.object(module.time,'sleep') as sleep,patch.object(module.os,'_exit') as exit,patch.object(module.sys,'stderr'):
                callback()
            sleep.assert_called_once_with(timeout);exit.assert_called_once_with(29)
            # Two constructions since SD-1: the watchdog arm (call 1) and its
            # bounded stderr-diagnostic helper, constructed exactly once when
            # the watchdog fires (call 2).  Both are daemon threads.
            assert thread.call_count==2
            names=[c.kwargs['name'] for c in thread.call_args_list]
            assert names==['shutdown-watchdog','shutdown-watchdog-diagnostic']
            assert all(c.kwargs['daemon'] is True for c in thread.call_args_list)
            assert thread.return_value.start.call_count==2
    objects['audio'].begin_shutdown.assert_called_once();objects['bluetooth'].begin_shutdown.assert_called_once()

@pytest.mark.parametrize('key,bad',[
    *[(key,bad) for key in ('EXIT_CODE_SUCCESS','EXIT_CODE_LOCK_FAILED','EXIT_CODE_STARTUP_FAILED','EXIT_CODE_FORCED_SHUTDOWN') for bad in (-1,256,1.5,True)],
    ('MAIN_LOOP_TICK',0),('MAIN_LOOP_TICK',31),('MAIN_LOOP_TICK','nan'),
    ('SHUTDOWN_WATCHDOG_TIMEOUT','nan'),('SHUTDOWN_WATCHDOG_TIMEOUT','inf'),('SHUTDOWN_WATCHDOG_TIMEOUT',threading.TIMEOUT_MAX*2),('SHUTDOWN_WATCHDOG_TIMEOUT','bad'),
])
def test_invalid_runtime_policy_preflight_and_direct_capture(key,bad):
    cfg=config({'APP':{key:bad}})
    assert any('APP.'+key in e for e in ConfigValidator.validate(cfg,CONFIG_SCHEMA))
    with pytest.raises(ValueError):ApplicationRuntimeSettings.from_config(cfg)


def test_precedence_freezing_overlay_and_actual_restart_classification():
    cfg=config({'APP':{'MAIN_LOOP_TICK':.8}},['--app-main-loop-tick=.6'])
    with patch.dict('os.environ',{'ASHA_APP_MAIN_LOOP_TICK':'.3'}):snapshot=ApplicationRuntimeSettings.from_config(cfg)
    assert snapshot.main_loop_tick==.3
    with pytest.raises(FrozenInstanceError):snapshot.main_loop_tick=.1
    session=SessionConfig(cfg);session.set('APP.MAIN_LOOP_TICK',.9)
    assert ApplicationRuntimeSettings.from_config(session).main_loop_tick==.9
    assert snapshot.main_loop_tick==.3
    classifier=ConfigChangeHandler(Mock(),Mock(),Mock())
    for key,_ in ApplicationRuntimeSettings.CONFIG_KEYS.values():assert classifier.classify(key)=='session_restart'


def test_invalid_policy_aborts_real_bootstrap_before_startup_resources(tmp_path):
    from test_no_device_startup import invoke
    assert invoke(tmp_path, {'APP': {'PRIMARY_DEVICES': ['Aid'], 'EXIT_CODE_SUCCESS': 256}})==4


@pytest.mark.parametrize('value',[10**1000,-10**1000])
def test_unrepresentable_direct_watchdog_rejected(value):
    with pytest.raises(ValueError):ApplicationRuntimeSettings(shutdown_watchdog_timeout=value)

