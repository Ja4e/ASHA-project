"""Explicit legacy scan-wait inputs, preserved active default, real cleanup path."""
from contextlib import ExitStack
from unittest.mock import Mock,patch
import json
import subprocess
import threading
import pytest
from asha_manager.config.defaults import DEFAULTS
from asha_manager.config.settings import ScannerSettings
from asha_manager.config.loader import ConfigResolver,ConfigValidator
from asha_manager.config.schema import CONFIG_SCHEMA
from asha_manager.config.session_config import SessionConfig
from asha_manager.config.change_handler import ConfigChangeHandler
from asha_manager.bluetooth import scanner as module
from test_configuration_rewiring import config
from test_scanner_profiles import make

ALIAS='PROCESS.SCAN_WAIT_TIMEOUT';CANONICAL='APP.SCANNER_PROC_WAIT_TIMEOUT'
@pytest.fixture(autouse=True)
def env():
    with patch.dict('os.environ',{},clear=True):yield


def test_registered_historical_five_preserved_but_effective_default_is_two():
    assert DEFAULTS['PROCESS']['SCAN_WAIT_TIMEOUT']==5.
    assert DEFAULTS['APP']['SCANNER_PROC_WAIT_TIMEOUT']==2.
    cfg,owner,_=make()
    assert cfg.get(ALIAS,float)==cfg.get(CANONICAL,float)==owner._proc_wait_timeout==2.
    assert cfg.get_raw(ALIAS) is None

@pytest.mark.parametrize('data,argv,environment,expected',[
    ({'PROCESS':{'SCAN_WAIT_TIMEOUT':.12}},[],{},.12),
    ({'PROCESS':{'SCAN_WAIT_TIMEOUT':5}},[],{},5),
    ({'PROCESS':{'SCAN_WAIT_TIMEOUT':5},'APP':{'SCANNER_PROC_WAIT_TIMEOUT':2}},[],{},2),
    ({'APP':{'SCANNER_PROC_WAIT_TIMEOUT':.1}},['--process-scan-wait-timeout=.2'],{},.2),
    ({},['--app-scanner-proc-wait-timeout=.3','--process-scan-wait-timeout=.2'],{},.3),
    ({},['--process-scan-wait-timeout=.2','--app-scanner-proc-wait-timeout=.3'],{},.3),
    ({},['--app-scanner-proc-wait-timeout=.3'],{'ASHA_PROCESS_SCAN_WAIT_TIMEOUT':'.4'},.4),
    ({},[],{'ASHA_PROCESS_SCAN_WAIT_TIMEOUT':'.4','ASHA_APP_SCANNER_PROC_WAIT_TIMEOUT':'.5'},.5),
    ({'PROCESS':{'SCAN_WAIT_TIMEOUT':.2}},[],{'ASHA_APP_SCANNER_PROC_WAIT_TIMEOUT':'0'},0),
])
def test_both_spellings_source_tiers_and_same_tier_canonical_priority(data,argv,environment,expected):
    with patch.dict('os.environ',environment):
        cfg=config(data,argv)
        assert cfg.get(ALIAS,float)==cfg.get(CANONICAL,float)==expected
        assert ScannerSettings.from_config(cfg).proc_wait_timeout==expected

@pytest.mark.parametrize('timeout',[0,.13,5.])
@pytest.mark.parametrize('escalate',[False,True])
def test_actual_termination_and_postkill_waits_use_snapshot_not_join_budget(timeout,escalate):
    cfg,owner,_=make({'PROCESS':{'SCAN_WAIT_TIMEOUT':timeout},'APP':{'SCAN_THREAD_JOIN_TIMEOUT':.71},'SCAN':{'WRAPPER_CMD':[]}})
    cfg._loader._file_data['PROCESS']['SCAN_WAIT_TIMEOUT']=19
    proc=Mock();proc.poll.return_value=None;proc.stdout.fileno.return_value=11
    proc.wait.side_effect=[subprocess.TimeoutExpired('fake',timeout),0] if escalate else [0]
    def read(*args):owner._scan_stop.set();return b''
    with ExitStack() as stack:
        stack.enter_context(patch.object(module.subprocess,'Popen',return_value=proc))
        stack.enter_context(patch.object(module.fcntl,'fcntl'))
        stack.enter_context(patch.object(module.select,'select',return_value=([11],[],[])))
        stack.enter_context(patch.object(module.os,'read',side_effect=read))
        stack.enter_context(patch.object(ConfigResolver,'get',side_effect=AssertionError('late read')))
        owner._scan_worker_bluetoothctl()
    assert [c.kwargs['timeout'] for c in proc.wait.call_args_list]==[timeout]*(2 if escalate else 1)
    proc.terminate.assert_called_once();assert proc.kill.call_count==int(escalate)
    proc.stdin.close.assert_called_once();proc.stdout.close.assert_called_once()
    thread=Mock();owner._scan_thread=thread;owner.stop(permanent=False)
    thread.join.assert_called_once_with(timeout=.71)
    assert ScannerSettings.from_config(cfg).proc_wait_timeout==19

@pytest.mark.parametrize('bad',[-1,True,float('nan'),float('inf'),threading.TIMEOUT_MAX*2,'random:1,2','bad'])
def test_invalid_legacy_budget_rejected_before_pool(bad):
    cfg=config({'PROCESS':{'SCAN_WAIT_TIMEOUT':bad}})
    assert ConfigValidator.validate(cfg,CONFIG_SCHEMA)
    with patch.object(module,'ThreadPoolExecutor') as pool:
        with pytest.raises(ValueError):make({'PROCESS':{'SCAN_WAIT_TIMEOUT':bad}})
        pool.assert_not_called()


def test_prefix_overlay_save_reconstruction_and_shared_schema(tmp_path):
    cfg=config({'ENV':{'PREFIX':'AID_'}})
    with patch.dict('os.environ',{'AID_PROCESS_SCAN_WAIT_TIMEOUT':'.21','ASHA_APP_SCANNER_PROC_WAIT_TIMEOUT':'99'}):
        original=ScannerSettings.from_config(cfg);assert original.proc_wait_timeout==.21
        session=SessionConfig(cfg);session.set(ALIAS,.31)
        assert ScannerSettings.from_config(session).proc_wait_timeout==.31
        session.set(CANONICAL,.41);session.set(ALIAS,.51)
        assert session.get(ALIAS,float)==session.get(CANONICAL,float)==.41
        assert original.proc_wait_timeout==.21
        path=tmp_path/'config.json';session.save(str(path))
    data=json.loads(path.read_text());assert config(data).get(ALIAS,float)==.41
    errors,warnings=ConfigValidator.file_diagnostics(data)
    assert not errors and not any('conflicts' in w for w in warnings)     # one canonical path saved
    assert CONFIG_SCHEMA[ALIAS]==CONFIG_SCHEMA[CANONICAL]
    handler=ConfigChangeHandler(Mock(),Mock(),Mock())
    assert handler.classify(ALIAS)==handler.classify(CANONICAL)=='session_restart'

