"""Scanner consumers with fake pools, threads, processes, reads and clock."""
from dataclasses import FrozenInstanceError, replace
from types import SimpleNamespace
from unittest.mock import Mock, patch
from contextlib import ExitStack
import subprocess

import pytest
from asha_manager.config.settings import ScannerSettings
from asha_manager.config.loader import ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.config.session_config import SessionConfig
from asha_manager.bluetooth import scanner as module
from test_configuration_rewiring import config, bootstrap_settings

@pytest.fixture(autouse=True)
def environment():
    with patch.dict('os.environ',{},clear=True):yield


def make(data=None, native=False):
    cfg=config(data or {})
    settings=bootstrap_settings('scanner_settings',cfg)
    settings=replace(settings,use_dbus=native)
    context=SimpleNamespace(event_bus=Mock(),re_new=Mock(),re_chg=Mock())
    backend=Mock()
    with patch.object(module,'ThreadPoolExecutor') as pool:
        m=module.BluetoothScanner(settings,context,backend,['target'],[],Mock())
    return cfg,m,pool


def test_command_prefixes_are_copied_and_real_popen_gets_fresh_argv():
    data={'SCAN':{'WRAPPER_CMD':['wrapper','flag']},'BTP':{'BLUETOOTHCTL_CMD':['client','arg']}}
    cfg,m,_=make(data)
    data['SCAN']['WRAPPER_CMD'].append('mutated');data['BTP']['BLUETOOTHCTL_CMD'].append('mutated')
    assert m._build_scan_cmd()==['wrapper','flag','client','arg']
    result=m._build_scan_cmd();result.append('changed')
    assert m._build_scan_cmd()==['wrapper','flag','client','arg']
    with pytest.raises(FrozenInstanceError):m.settings.scan_command='scan off'


def test_reader_commands_select_read_reap_and_restart_use_captured_policy():
    cfg,m,_=make({'SCAN':{'COMMAND':'scan le','WRAPPER_CMD':[],'RESTART_DELAY':.17},
                  'APP':{'SCANNER_SELECT_TIMEOUT':.09,'SCANNER_READ_BUF_SIZE':17,'SCANNER_PROC_WAIT_TIMEOUT':.12}})
    cfg._loader._file_data['SCAN']['COMMAND']='scan off'
    proc=Mock();proc.poll.return_value=None;proc.stdout.fileno.return_value=11
    proc.wait.side_effect=[subprocess.TimeoutExpired('fake',.12),0]
    m.consume_scan_chunk=Mock(return_value='')
    def read(fd,size):m._scan_stop.set();return b'wire data\n'
    with ExitStack() as stack:
        popen=stack.enter_context(patch.object(module.subprocess,'Popen',return_value=proc))
        stack.enter_context(patch.object(module.fcntl,'fcntl'))
        select=stack.enter_context(patch.object(module.select,'select',return_value=([11],[],[])))
        read_mock=stack.enter_context(patch.object(module.os,'read',side_effect=read))
        wait=stack.enter_context(patch.object(m._scan_stop,'wait',wraps=m._scan_stop.wait))
        m._scan_worker_bluetoothctl()
    assert popen.call_args.args[0]==list(m.settings.bluetoothctl_cmd)
    proc.stdin.write.assert_called_once_with(b'scan le\n')
    select.assert_called_once_with([11],[],[],.09);read_mock.assert_called_once_with(11,17)
    assert [c.kwargs['timeout'] for c in proc.wait.call_args_list]==[.12,.12]
    proc.terminate.assert_called_once();proc.kill.assert_called_once()
    proc.stdin.close.assert_called_once();proc.stdout.close.assert_called_once()
    wait.assert_called_once_with(.17)


def test_enumeration_interval_and_pool_size_reach_real_consumers():
    cfg,m,pool=make({'SCAN':{'POLL_INTERVAL':.25},'APP':{'CONNECT_WORKER_POOL_SIZE':3}})
    pool.assert_called_once_with(max_workers=3,thread_name_prefix='connect_pool')
    m.backend.scan_devices.return_value={'mac':'target'};m._maybe_dispatch=Mock()
    cfg._loader._file_data['SCAN']['POLL_INTERVAL']=9
    with patch.object(m._scan_stop,'wait',return_value=True) as wait:m._enumerate_worker()
    wait.assert_called_once_with(.25);m._maybe_dispatch.assert_called_once_with('mac','target')


@pytest.mark.parametrize('native,threads',[(False,2),(True,1)])
def test_backend_mode_changes_discovery_path_without_real_threads(native,threads):
    _,m,_=make(native=native)
    with patch.object(module.threading,'Thread') as thread:m.start()
    assert thread.call_count==threads
    assert m.backend._proxy.start_scan.call_count==int(native)


def test_join_budget_is_cached_for_each_owned_scanner_thread():
    cfg,m,_=make({'APP':{'SCAN_THREAD_JOIN_TIMEOUT':.14}})
    cfg._loader._file_data['APP']['SCAN_THREAD_JOIN_TIMEOUT']=99
    first=Mock();second=Mock();m._scan_thread=first;m._enumerate_thread=second
    m.stop(permanent=False)
    first.join.assert_called_once_with(timeout=.14);second.join.assert_called_once_with(timeout=.14)


@pytest.mark.parametrize('ttl,now,removed',[(0.,99.,False),(2.,22.,False),(2.,22.001,True)])
def test_processed_ttl_preserves_zero_disable_and_strict_expiry(ttl,now,removed):
    _,m,_=make({'APP':{'PROCESSED_TTL':ttl}});m._processed={'old':20.}
    with patch.object(module.time,'monotonic',return_value=now):m._prune_processed_locked()
    assert ('old' not in m._processed) is removed


@pytest.mark.parametrize('capacity',[0,2])
def test_capacity_retains_historical_overflow_clear_all_policy(capacity):
    _,m,_=make({'APP':{'SCANNER_MAX_PROCESSED_SIZE':capacity}})
    m._processed={str(i):1. for i in range(capacity+1)}
    m._prune_processed_locked();assert not m._processed


@pytest.mark.parametrize('fallback',[None,0.])
def test_direct_legacy_poll_fallback_and_optional_wrapper_are_preserved(fallback):
    _,m,_=make()
    settings=replace(m.settings,dbus_poll_interval=.19,poll_interval=fallback,scan_wrapper_cmd=None)
    assert settings.poll_interval==.19 and settings.scan_wrapper_cmd==()
    with patch.object(module,'ThreadPoolExecutor'):
        rebuilt=module.BluetoothScanner(settings,SimpleNamespace(event_bus=Mock(),re_new=Mock(),re_chg=Mock()),Mock(),[],[],Mock())
    with patch.object(rebuilt._scan_stop,'wait',return_value=True) as wait:
        rebuilt.backend.scan_devices.return_value={};rebuilt._enumerate_worker()
    wait.assert_called_once_with(.19)


def test_production_registered_poll_value_beats_legacy_fallback_setting():
    cfg,m,_=make({'SCAN':{'DBUS_POLL_INTERVAL':.19}})
    assert m._poll_interval==2.  # registered SCAN.POLL_INTERVAL wins, not invented alias


def test_empty_wrapper_disables_it_and_wrapper_failure_uses_same_client_prefix():
    _,m,_=make({'SCAN':{'WRAPPER_CMD':['wrapper']},'BTP':{'BLUETOOTHCTL_CMD':['client','flag']}})
    seen=[]
    def fail(cmd,**kwargs):
        seen.append(cmd)
        if len(seen)==2:m._scan_stop.set()
        raise FileNotFoundError(2, 'mock', cmd[0])
    with patch.object(module.subprocess,'Popen',side_effect=fail),patch.object(module.time,'sleep'):
        m._scan_worker_bluetoothctl()
    assert seen==[['wrapper','client','flag'],['client','flag']]
    assert m._scan_wrapper_unavailable


@pytest.mark.parametrize('section,key,value',[
 ('APP','CONNECT_WORKER_POOL_SIZE',0),('APP','CONNECT_WORKER_POOL_SIZE',65),('APP','CONNECT_WORKER_POOL_SIZE',1.5),
 ('APP','SCANNER_READ_BUF_SIZE',0),('APP','SCANNER_READ_BUF_SIZE',1.5),
 ('APP','SCANNER_MAX_PROCESSED_SIZE',-1),('APP','SCANNER_MAX_PROCESSED_SIZE',1.5),
 ('APP','SCANNER_SELECT_TIMEOUT',0),('APP','SCANNER_PROC_WAIT_TIMEOUT',-1),
 ('APP','SCAN_THREAD_JOIN_TIMEOUT','inf'),('APP','PROCESSED_TTL',-1),
 ('SCAN','DBUS_POLL_INTERVAL',0),('SCAN','POLL_INTERVAL','bad'),
 ('SCAN','RESTART_DELAY','nan'),('SCAN','COMMAND','scan on\npair X'),
 ('SCAN','COMMAND','pair X'),('SCAN','COMMAND',''),('SCAN','WRAPPER_CMD',{'bad':1}),
 ('SCAN','WRAPPER_CMD',['']),('BTP','BLUETOOTHCTL_CMD',[]),
])
def test_bad_profiles_fail_preflight_and_bootstrap_before_pool(section,key,value):
    cfg=config({section:{key:value}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    with patch.object(module,'ThreadPoolExecutor') as pool:
        with pytest.raises(ValueError):bootstrap_settings('scanner_settings',cfg)
        pool.assert_not_called()


def test_session_overlay_does_not_floor_worker_count():
    cfg=SessionConfig(config());cfg.set('APP.CONNECT_WORKER_POOL_SIZE',2.5)
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    with pytest.raises(ValueError):ScannerSettings.from_config(cfg)


def test_scan_alias_env_priority_reaches_cached_wire_request():
    cfg=config({'SCAN':{'COMMAND':'scan on'}},argv=['--scan-command=scan bredr'])
    with patch.dict('os.environ',{'ASHA_SCAN_ON_CMD':'scan off'}):settings=bootstrap_settings('scanner_settings',cfg)
    assert settings.scan_request==b'scan off\n'
    with patch.dict('os.environ',{'ASHA_SCAN_ON_CMD':'scan off','ASHA_SCAN_COMMAND':'scan le'}):
        assert bootstrap_settings('scanner_settings',cfg).scan_request==b'scan le\n'


@pytest.mark.parametrize('key',list(ScannerSettings.CONFIG_KEYS.values())+['SCAN.ON_CMD'])
def test_retained_scanner_policy_requires_session_reconstruction(key):
    assert ConfigChangeHandler(Mock(),Mock(),Mock()).classify(key)=='session_restart'


def test_scanner_stop_start_does_not_apply_source_command_change():
    cfg,m,_=make({'SCAN':{'COMMAND':'scan le'}})
    cfg._loader._file_data['SCAN']['COMMAND']='scan off'
    with patch.object(module.threading,'Thread'):
        m.start();m.stop(permanent=False);m.start()
    assert m.settings.scan_request==b'scan le\n'
    assert bootstrap_settings('scanner_settings',cfg).scan_request==b'scan off\n'

