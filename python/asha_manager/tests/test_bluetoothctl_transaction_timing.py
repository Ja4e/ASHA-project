"""Transaction timing consumers with fake children, clock and status probes."""
from dataclasses import FrozenInstanceError
from unittest.mock import Mock,call,patch
import threading
import pytest
from asha_manager.config.settings import BluetoothctlTransactionTiming
from asha_manager.config.loader import ConfigValidator,ConfigResolver
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.bluetooth.bluetoothctl import pool as module
from test_bluetoothctl_command_profile import make
from test_configuration_rewiring import config,bootstrap_settings
from test_bluetooth_startup import Clock
from test_configuration_rewiring import force_fields

MAC='AA:BB:CC:DD:EE:FF'
KEYS=BluetoothctlTransactionTiming.CONFIG_KEYS
@pytest.fixture(autouse=True)
def env():
    with patch.dict('os.environ',{},clear=True):yield

@pytest.mark.parametrize('values',[
 {'GATT_TIMEOUT':'static:0.21','GATT_SELECT_TIMEOUT':'static:0.12','GATT_WRITE_TIMEOUT':'static:0.32','ECHO_TIMEOUT':'static:0.14','WRITE_DELAY':'static:0.07'},
 {'GATT_TIMEOUT':'static:0','GATT_SELECT_TIMEOUT':'static:0','GATT_WRITE_TIMEOUT':'static:0','ECHO_TIMEOUT':'static:0','WRITE_DELAY':'static:0'},
])
def test_all_five_budgets_reach_actual_echo_sends_and_pacing(values):
    cfg,settings,pool=make({'BTP':values})
    expected=[float(values[key][7:]) for key in ('GATT_TIMEOUT','GATT_SELECT_TIMEOUT','GATT_WRITE_TIMEOUT','ECHO_TIMEOUT')]
    pacing=float(values['WRITE_DELAY'][7:])
    for name in KEYS:force_fields(settings, **{name: 'static:9'})
    cfg._loader._file_data['BTP'].update({key:'static:9' for key in values})
    proc=Mock();proc.send.side_effect=[pool._connect_marker,'',pool._write_success_marker,pool._marker_prefix+'1'];pool._pool.append(proc)
    with patch.object(module.time,'sleep') as sleep,patch.object(ConfigResolver,'get',side_effect=AssertionError('late lookup')):
        assert pool.execute(MAC,'1234','ff')
    assert [c.kwargs['timeout'] for c in proc.send.call_args_list]==expected
    assert [c.args[0] for c in sleep.call_args_list]==([pacing] if pacing else [])

@pytest.mark.parametrize('override,expected',[(None,.24),(0,0),(.11,.11)])
def test_returncode_communicate_uses_captured_or_explicit_budget(override,expected):
    _,_,pool=make({'BTP':{'GATT_METHOD':'returncode','GATT_TIMEOUT':'static:0.24'}})
    proc=Mock();proc.returncode=0;proc.communicate.return_value=('','')
    with patch.object(module.subprocess,'Popen',return_value=proc):assert pool.execute(MAC,'1234','ff',timeout=override)
    assert proc.communicate.call_args.kwargs['timeout']==expected

@pytest.mark.parametrize('raw,cap',[('',.3),(' ',.3),('static:0.1',.1),('0',0),('static:0',0)])
def test_readiness_blank_inherits_but_zero_never_falls_back(raw,cap):
    _,_,pool=make({'BTP':{'GATT_TIMEOUT':'static:0.3','SERVICES_RESOLVED_TIMEOUT':raw,'SERVICES_RESOLVED_POLL_INTERVAL':.07}})
    clock=Clock();proc=Mock();proc.send_quiet.return_value='ServicesResolved: no'
    pool.dbus_property_reader=Mock(return_value=False);pool._pool.append(proc)
    with patch.object(module.time,'monotonic',side_effect=clock.now),patch.object(module.time,'sleep',side_effect=clock.sleep),patch.object(pool,'_pop',wraps=pool._pop) as pop:
        assert not pool.wait_services_resolved(MAC)
    assert clock.t==pytest.approx(cap)
    if cap==0:
        pop.assert_not_called();proc.send_quiet.assert_not_called();pool.dbus_property_reader.assert_not_called()
    else:pop.assert_called_once()


def test_zero_readiness_override_suppresses_positive_configured_cap():
    _,_,pool=make({'BTP':{'SERVICES_RESOLVED_TIMEOUT':'static:0.5'}})
    with patch.object(pool,'_pop') as pop:
        assert not pool.wait_services_resolved(MAC,timeout=0)
    pop.assert_not_called()

ZERO_SKIP_LOG = ("services-resolved wait for %s skipped: readiness budget is 0 "
                 "(BTP.SERVICES_RESOLVED_TIMEOUT, or BTP.GATT_TIMEOUT when that is empty)")


@pytest.mark.parametrize('data,override', [
    ({'SERVICES_RESOLVED_TIMEOUT': 'static:0'}, None),
    ({'SERVICES_RESOLVED_TIMEOUT': '', 'GATT_TIMEOUT': 'static:0'}, None),
    ({'SERVICES_RESOLVED_TIMEOUT': 'static:0.5'}, 0),
])
def test_zero_readiness_budget_logs_the_skip(data, override):
    """#7: 0 keeps meaning "skip the wait", and now says so at DEBUG."""
    _, _, pool = make({'BTP': data})
    with patch.object(pool, '_pop') as pop:
        assert not pool.wait_services_resolved(MAC, timeout=override)
    pop.assert_not_called()
    pool.logger.debug.assert_any_call(ZERO_SKIP_LOG, MAC)


def test_positive_readiness_budget_does_not_log_the_skip():
    _, _, pool = make({'BTP': {'GATT_TIMEOUT': 'static:0.3', 'SERVICES_RESOLVED_POLL_INTERVAL': .07}})
    clock = Clock(); proc = Mock(); proc.send_quiet.return_value = 'ServicesResolved: no'
    pool.dbus_property_reader = Mock(return_value=False); pool._pool.append(proc)
    with patch.object(module.time, 'monotonic', side_effect=clock.now), \
            patch.object(module.time, 'sleep', side_effect=clock.sleep):
        assert not pool.wait_services_resolved(MAC)
    assert call(ZERO_SKIP_LOG, MAC) not in pool.logger.debug.call_args_list

@pytest.mark.parametrize('raw,sampler,args,result',[
 ('random:1,3','randint',(1,3),2.),('random:0.1,0.3','uniform',(.1,.3),.2),('random:[0.1,0.3]','choice',((.1,.3),),.3)])
def test_sampling_once_per_owner_and_whole_recipe_preflight_without_draw(raw,sampler,args,result):
    data={'BTP':{key.split('.')[1]:'static:0.2' for key in KEYS.values()},'DBUS':{'AGENT':True}}
    data['PP']={'DRAIN_TIMEOUT':.01,'SELECT_TIMEOUT':.01,'READ_TIMEOUT':.01,'SEND_SLEEP':0.,'TERMINATE_WAIT':.01}
    data['BTP']['GATT_TIMEOUT']=raw;cfg=config(data)
    with patch('asha_manager.config.loader.random.'+sampler,return_value=result) as draw:
        BluetoothctlTransactionTiming.from_config(cfg,sample=False)
        draw.assert_not_called()
        settings=bootstrap_settings('pool_settings',cfg)
        pool=module.BluetoothctlPool(settings,cfg,Mock())
        assert draw.call_args.args==args and draw.call_count==1
        cfg._loader._file_data['BTP']['GATT_TIMEOUT']='static:9'
        proc=Mock();proc.returncode=0;proc.communicate.return_value=('','')
        with patch.object(module.subprocess,'Popen',return_value=proc),patch.object(module,'PersistentProcess'):
            pool._execute_returncode(MAC,'1234','ff');pool.close_all(permanent=False);pool.start();pool._execute_returncode(MAC,'1234','ff')
        assert draw.call_count==1
        assert all(c.kwargs['timeout']==result for c in proc.communicate.call_args_list)

@pytest.mark.parametrize('key',list(KEYS.values()))
@pytest.mark.parametrize('bad',['random:[0.1,-1]','random:2,1','static:nan','static:inf','bad'])
def test_whole_domain_rejects_before_pool_resources(key,bad):
    cfg=config({'BTP':{key.split('.')[1]:bad}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    settings=bootstrap_settings('pool_settings',cfg)
    with patch.object(module.threading,'Lock') as lock,patch.object(module,'PersistentProcess') as proc:
        with pytest.raises(ValueError):module.BluetoothctlPool(settings,cfg,Mock())
        lock.assert_not_called();proc.assert_not_called()

@pytest.mark.parametrize('bad',[-1,True,float('nan'),float('inf'),threading.TIMEOUT_MAX*2,'1'])
def test_invalid_call_budget_rejected_before_transport_work(bad):
    _,_,pool=make()
    with patch.object(pool,'_pop') as pop,patch.object(pool,'_execute_echo') as execute:
        with pytest.raises(ValueError):pool.execute(MAC,'1234','ff',timeout=bad)
        with pytest.raises(ValueError):pool.wait_services_resolved(MAC,timeout=bad)
        pop.assert_not_called();execute.assert_not_called()


def test_precedence_freezing_overlay_and_session_classification():
    cfg=config({'BTP':{'GATT_TIMEOUT':'static:0.8'}},argv=['--btp-gatt-timeout=static:0.6'])
    with patch.dict('os.environ',{'ASHA_BTP_GATT_TIMEOUT':'static:0.3'}):snapshot=BluetoothctlTransactionTiming.from_config(cfg)
    assert snapshot.gatt_timeout==.3
    with pytest.raises(FrozenInstanceError):snapshot.gatt_timeout=.9
    session=SessionConfig(cfg);session.set('BTP.GATT_TIMEOUT','static:0.9')
    assert BluetoothctlTransactionTiming.from_config(session).gatt_timeout==.9
    assert snapshot.gatt_timeout==.3
    classifier=ConfigChangeHandler(Mock(),Mock(),Mock())
    for key in KEYS.values():assert classifier.classify(key)=='session_restart'

